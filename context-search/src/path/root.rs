//! Path roots (legacy `path::accessors::root`): a graph token or a query
//! pattern.

use std::{
    fmt::Debug,
    hash::Hash,
    sync::Arc,
};

use context_trace::{
    AtomPosition,
    graph::{
        vertex::{
            CommittedIndex,
            VertexId,
            wide::Wide,
        },
    },
    positioned::{
        check::expect_token,
        GraphRead,
        OccurrenceLocation,
    },
    Token,
    TokenWidth,
};

/// Root of a [`RolePath`](super::RolePath).
///
/// The stored steps descend from [`Self::steps_root`]. For a graph root
/// (a [`Token`]) that is the root itself and the first step is in the root;
/// for a [`QueryRoot`] it is the current pattern token (the root child), so
/// the steps may be empty.
pub trait PathRoot: Clone + Debug + PartialEq + Eq + Hash {
    /// Index type of the store the path lives in.
    type Index: VertexId;
    /// The token the stored steps descend from.
    fn steps_root(&self) -> Token<Self::Index>;
    /// Offset of [`Self::steps_root`] in root coordinates.
    fn steps_root_offset(&self) -> AtomPosition;
    /// Total width of the root.
    fn root_width(&self) -> TokenWidth;
    /// The root child of a path with root step `root_step` (top-down first
    /// stored step) and leaf `leaf`.
    fn root_child<G: GraphRead<Index = Self::Index> + ?Sized>(
        &self,
        graph: &G,
        root_step: Option<&OccurrenceLocation<Self::Index>>,
        leaf: Token<Self::Index>,
    ) -> Token<Self::Index>;
    /// Offset of the root child in root coordinates.
    fn root_child_offset(
        &self,
        root_step: Option<&OccurrenceLocation<Self::Index>>,
    ) -> AtomPosition;
    /// Move to the root child after [`Self::steps_root`] and return it;
    /// `None` (unchanged) if there is none.
    fn next_root_child(&mut self) -> Option<Token<Self::Index>>;
}

/// A graph root: steps start with the occurrence of the root child in it;
/// there is no next root child.
impl<I: VertexId> PathRoot for Token<I> {
    type Index = I;
    fn steps_root(&self) -> Token<I> {
        *self
    }
    fn steps_root_offset(&self) -> AtomPosition {
        AtomPosition::default()
    }
    fn root_width(&self) -> TokenWidth {
        Wide::width(self)
    }
    fn root_child<G: GraphRead<Index = I> + ?Sized>(
        &self,
        graph: &G,
        root_step: Option<&OccurrenceLocation<I>>,
        leaf: Token<I>,
    ) -> Token<I> {
        let step = root_step.expect("graph-rooted path has a root step");
        if step.child == leaf.index {
            leaf
        } else {
            expect_token(graph, step.child)
        }
    }
    fn root_child_offset(
        &self,
        root_step: Option<&OccurrenceLocation<I>>,
    ) -> AtomPosition {
        root_step.expect("graph-rooted path has a root step").offset
    }
    fn next_root_child(&mut self) -> Option<Token<I>> {
        None
    }
}

/// The shared data of [`QuerySegment`]s and [`QueryRoot`]s: the tokens
/// and the prefix sums of their widths, behind one thin pointer (search
/// states are moved by value; copy reduction plan C2).
#[derive(Debug)]
struct Shared<I: VertexId> {
    tokens: Box<[Token<I>]>,
    /// `widths[k]` is the summed width of `tokens[..k]` (`tokens.len() + 1`
    /// entries).
    widths: Box<[usize]>,
}

/// Logical tokens of `shared.tokens[start..]` behind an optional `head`.
fn logical<'a, I: VertexId>(
    shared: &'a Shared<I>,
    start: usize,
    head: Option<Token<I>>,
) -> impl DoubleEndedIterator<Item = Token<I>> + 'a {
    head.into_iter().chain(shared.tokens[start..].iter().copied())
}

fn logical_len<I: VertexId>(
    shared: &Shared<I>,
    start: usize,
    head: Option<Token<I>>,
) -> usize {
    head.is_some() as usize + shared.tokens.len() - start
}

fn logical_get<I: VertexId>(
    shared: &Shared<I>,
    start: usize,
    head: Option<Token<I>>,
    i: usize,
) -> Option<Token<I>> {
    match (head, i) {
        (Some(head), 0) => Some(head),
        (head, i) => shared
            .tokens
            .get(start + i - head.is_some() as usize)
            .copied(),
    }
}

fn logical_width<I: VertexId>(
    shared: &Shared<I>,
    start: usize,
    head: Option<Token<I>>,
) -> usize {
    head.map_or(0, |head| head.width().0) + shared.widths[shared.tokens.len()]
        - shared.widths[start]
}

/// A shared run of query tokens: a suffix `tokens[start..]` of a shared
/// sequence, optionally behind one `head` token, with the widths as shared
/// prefix sums. Taking a suffix or adding a head is O(1), so a reader can
/// probe every position of its input without copying the rest (copy
/// reduction plan C2).
///
/// Logical token `i` is `head` for `i == 0` with a head, else
/// `tokens[start + i − head.is_some()]`. Equality and hash cover the
/// logical tokens only.
#[derive(Clone)]
pub struct QuerySegment<I: VertexId = CommittedIndex> {
    shared: Arc<Shared<I>>,
    start: usize,
    head: Option<Token<I>>,
}

impl<I: VertexId> QuerySegment<I> {
    /// All of `tokens`, without a head.
    pub fn new(tokens: impl Into<Box<[Token<I>]>>) -> Self {
        let tokens = tokens.into();
        let widths = std::iter::once(0)
            .chain(tokens.iter().scan(0, |sum, token| {
                *sum += token.width().0;
                Some(*sum)
            }))
            .collect();
        Self {
            shared: Arc::new(Shared { tokens, widths }),
            start: 0,
            head: None,
        }
    }
    /// The suffix from shared token `start` on, without a head (panics if
    /// `start` is past the end).
    pub fn at(
        &self,
        start: usize,
    ) -> Self {
        assert!(
            start <= self.shared.tokens.len(),
            "segment start {start} past the end"
        );
        Self {
            shared: self.shared.clone(),
            start,
            head: None,
        }
    }
    /// `head` followed by this segment's shared tokens (replaces a head).
    pub fn with_head(
        mut self,
        head: Token<I>,
    ) -> Self {
        self.head = Some(head);
        self
    }
    /// Number of logical tokens.
    pub fn len(&self) -> usize {
        logical_len(&self.shared, self.start, self.head)
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// Logical token `i`.
    pub fn get(
        &self,
        i: usize,
    ) -> Option<Token<I>> {
        logical_get(&self.shared, self.start, self.head, i)
    }
    /// The logical tokens.
    pub fn tokens(&self) -> impl DoubleEndedIterator<Item = Token<I>> + '_ {
        logical(&self.shared, self.start, self.head)
    }
    /// The summed width of the logical tokens (O(1)).
    pub fn width(&self) -> usize {
        logical_width(&self.shared, self.start, self.head)
    }
}

impl<I: VertexId> From<Vec<Token<I>>> for QuerySegment<I> {
    fn from(tokens: Vec<Token<I>>) -> Self {
        Self::new(tokens)
    }
}

impl<I: VertexId> Debug for QuerySegment<I> {
    fn fmt(
        &self,
        f: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        f.debug_list().entries(self.tokens()).finish()
    }
}

impl<I: VertexId> PartialEq for QuerySegment<I> {
    fn eq(
        &self,
        other: &Self,
    ) -> bool {
        (Arc::ptr_eq(&self.shared, &other.shared)
            && self.start == other.start
            && self.head == other.head)
            || (self.len() == other.len() && self.tokens().eq(other.tokens()))
    }
}

impl<I: VertexId> Eq for QuerySegment<I> {}

/// Hashes as the slice of its logical tokens.
impl<I: VertexId> Hash for QuerySegment<I> {
    fn hash<H: std::hash::Hasher>(
        &self,
        state: &mut H,
    ) {
        state.write_usize(self.len());
        for token in self.tokens() {
            token.hash(state);
        }
    }
}

/// A token-sequence query as root (legacy `PatternEndPath` root): the root
/// children are the logical tokens of a [`QuerySegment`], token `entry` at
/// query position `entry_position`.
///
/// The query is shared: every search state holds a query path, and the
/// reader's queries are the rest of its input, so a copy per state would
/// make each step linear in the input length (reader scaling plan S5).
/// Search nodes are moved by value, so the segment is stored flat in 40
/// bytes: the first query token is always the `head` (a segment without a
/// head starts one shared token later) and `start` and `entry` are 32-bit.
/// Equality and hash cover the logical tokens, `entry` and
/// `entry_position`, never the backing data.
#[derive(Clone)]
pub struct QueryRoot<I: VertexId = CommittedIndex> {
    shared: Arc<Shared<I>>,
    head: Token<I>,
    start: u32,
    entry: u32,
    entry_position: AtomPosition,
}

impl<I: VertexId> Debug for QueryRoot<I> {
    fn fmt(
        &self,
        f: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        f.debug_struct("QueryRoot")
            .field("pattern", &self.query())
            .field("width", &self.width())
            .field("entry", &self.entry)
            .field("entry_position", &self.entry_position)
            .finish()
    }
}

impl<I: VertexId> PartialEq for QueryRoot<I> {
    fn eq(
        &self,
        other: &Self,
    ) -> bool {
        self.entry == other.entry
            && self.entry_position == other.entry_position
            && ((Arc::ptr_eq(&self.shared, &other.shared)
                && self.start == other.start
                && self.head == other.head)
                || (self.len() == other.len() && self.tokens().eq(other.tokens())))
    }
}

impl<I: VertexId> Eq for QueryRoot<I> {}

impl<I: VertexId> Hash for QueryRoot<I> {
    fn hash<H: std::hash::Hasher>(
        &self,
        state: &mut H,
    ) {
        state.write_usize(self.len());
        for token in self.tokens() {
            token.hash(state);
        }
        self.entry.hash(state);
        self.entry_position.hash(state);
    }
}

impl<I: VertexId> QueryRoot<I> {
    /// At the first query token; `None` for an empty pattern.
    pub fn new(pattern: Vec<Token<I>>) -> Option<Self> {
        Self::from_segment(QuerySegment::new(pattern))
    }
    /// At the first token of `query`; `None` if it is empty. O(1).
    pub fn from_segment(query: QuerySegment<I>) -> Option<Self> {
        let (head, start) = match query.head {
            Some(head) => (head, query.start),
            None => (*query.shared.tokens.get(query.start)?, query.start + 1),
        };
        u32::try_from(query.shared.tokens.len()).expect("query segment beyond u32");
        Some(Self {
            shared: query.shared,
            head,
            start: start as u32,
            entry: 0,
            entry_position: AtomPosition::default(),
        })
    }
    /// The query (shares its tokens).
    pub fn query(&self) -> QuerySegment<I> {
        QuerySegment {
            shared: self.shared.clone(),
            start: self.start as usize,
            head: Some(self.head),
        }
    }
    /// Number of query tokens.
    pub fn len(&self) -> usize {
        logical_len(&self.shared, self.start as usize, Some(self.head))
    }
    /// Query token `i`.
    pub fn get(
        &self,
        i: usize,
    ) -> Option<Token<I>> {
        logical_get(&self.shared, self.start as usize, Some(self.head), i)
    }
    /// The query tokens.
    pub fn tokens(&self) -> impl DoubleEndedIterator<Item = Token<I>> + '_ {
        logical(&self.shared, self.start as usize, Some(self.head))
    }
    /// The summed width of the query (O(1)).
    pub fn width(&self) -> usize {
        logical_width(&self.shared, self.start as usize, Some(self.head))
    }
    /// Index of the current query token.
    pub fn entry(&self) -> usize {
        self.entry as usize
    }
    /// Query position of the current query token.
    pub fn entry_position(&self) -> AtomPosition {
        self.entry_position
    }
}

impl<I: VertexId> PathRoot for QueryRoot<I> {
    type Index = I;
    fn steps_root(&self) -> Token<I> {
        self.get(self.entry()).expect("entry inside the query")
    }
    fn steps_root_offset(&self) -> AtomPosition {
        self.entry_position
    }
    fn root_width(&self) -> TokenWidth {
        TokenWidth(self.width())
    }
    fn root_child<G: GraphRead<Index = I> + ?Sized>(
        &self,
        _graph: &G,
        _root_step: Option<&OccurrenceLocation<I>>,
        _leaf: Token<I>,
    ) -> Token<I> {
        self.steps_root()
    }
    fn root_child_offset(
        &self,
        _root_step: Option<&OccurrenceLocation<I>>,
    ) -> AtomPosition {
        self.entry_position
    }
    fn next_root_child(&mut self) -> Option<Token<I>> {
        let next = self.get(self.entry() + 1)?;
        self.entry_position += self.steps_root().width().0;
        self.entry += 1;
        Some(next)
    }
}
