//! Inactive accumulation scaffold; not called by the corpus-parsing pipeline.
//!
//! The pattern-building body remains commented out. Running this implementation
//! inserts root placeholders but does not construct their decompositions.

use derive_more::{
    Deref,
    DerefMut,
    IntoIterator,
};
use derive_new::new;
use itertools::Itertools;
use std::collections::VecDeque;
use tokio_util::sync::CancellationToken;

use crate::graph::{
    labelling::LabellingCtx,
    partitions::container::PartitionContainer,
    traversal::{
        direction::{
            TopDown,
            TraversalDirection,
        },
        pass::{
            RunResult,
            TraversalPass,
        },
        queue::Queue,
    },
    utils::cover::ChildCover,
    vocabulary::{
        entry::{
            HasVertexEntries,
            VertexCtx,
        },
        NGramId,
        ProcessStatus,
    },
};
use context_trace_legacy::{
    graph::{
        vertex::{
            data::{
                VertexData,
                VertexDataBuilder,
            },
            has_vertex_index::{
                HasVertexIndex,
                ToToken,
            },
            has_vertex_key::HasVertexKey,
            pattern::id::PatternId,
            token::Token,
            wide::Wide,
            ChildPatterns,
            VertexIndex,
        },
        Hypergraph,
    },
    HashMap,
    HashSet,
    VertexSet,
};

use crate::graph::{
    traversal::{
        queue::{
            LayeredQueue,
            LinearQueue,
        },
        visited::VisitTracking,
    },
    vocabulary::Vocabulary,
};

/// Unused traversal context for the accumulation scaffold.
#[derive(Debug, Deref, DerefMut)]
pub(crate) struct AccumulateCtx<'b> {
    /// Shared vocabulary and labels.
    #[deref]
    #[deref_mut]
    pub(crate) ctx: &'b mut LabellingCtx,
    /// Root placeholders created by queue initialization.
    pub(crate) result: Hypergraph,
    /// Visit storage used by the scaffold's admission condition.
    visited: <Self as VisitTracking>::Collection,
}

impl<'b> From<&'b mut LabellingCtx> for AccumulateCtx<'b> {
    /// Borrow shared labels and initialize an empty scaffold graph and visit set.
    fn from(ctx: &'b mut LabellingCtx) -> Self {
        Self {
            ctx,
            result: Default::default(),
            visited: Default::default(),
        }
    }
}
impl VisitTracking for AccumulateCtx<'_> {
    type Collection = HashSet<<Self as TraversalPass>::Node>;
    /// Expose the visit state consulted by the scaffold's admission condition.
    fn visited_mut(&mut self) -> &mut <Self as VisitTracking>::Collection {
        &mut self.visited
    }
}
impl TraversalPass for AccumulateCtx<'_> {
    type Node = NGramId;
    type NextNode = NGramId;
    type Queue = LinearQueue<Self>;
    /// Expose cancellation and vocabulary through the shared context.
    fn ctx(&self) -> &LabellingCtx {
        self.ctx
    }
    /// Create output placeholders for the corpus roots.
    fn start_queue(&mut self) -> RunResult<Self::Queue> {
        let queue =
            Self::Queue::from_iter(TopDown::starting_nodes(self.vocab()));
        for vk in queue.iter() {
            let data =
                self.vocab().containment.expect_vertex_data(vk.vertex_key());
            let builder =
                VertexDataBuilder::default().width(data.width()).key(**vk);
            self.result.insert_vertex_builder(builder);
        }
        Ok(queue)
    }
    /// Admit unvisited labels or leaves; only the leaf branch updates visits.
    ///
    /// The leaf branch checks whether insertion was attempted, not its boolean
    /// return value, so previously visited leaves still pass that branch.
    fn node_condition(
        &mut self,
        node: Self::Node,
    ) -> bool {
        (!self.visited_mut().contains(&node) && self.labels().contains(&node))
            || self
                .vocab()
                .leaves
                .contains(&node)
                .then(|| self.visited_mut().insert(node))
                .is_some()
    }
    /// Return no further work; decomposition construction is currently inactive.
    fn on_node(
        &mut self,
        node: &NGramId,
    ) -> RunResult<Option<Vec<Self::NextNode>>> {
        //let container = PartitionContainer::from_ngram(self, *node);
        //let entry = self.vocab.get_vertex(node).unwrap();

        //let pids: Vec<_> = std::iter::repeat_n((), container.len())
        //    .map(|_| PatternId::default())
        //    .collect();

        //let parent_data = self.result.expect_vertex_mut(node.vertex_key());

        //// child patterns with indices in containment
        //parent_data.children = pids.into_iter().zip(container).collect();

        //// child locations parent in self.graph, children indices in self.vocab.containment
        //let child_locations = parent_data
        //    .all_localized_children_iter()
        //    .into_iter()
        //    .map(|(l, c)| (l, *c))
        //    .collect_vec();

        // create child nodes in self.graph
        // set child parents and translate child indices to self.graph
        //for (loc, vi) in child_locations.iter().copied()
        //{
        //    let key = self.vocab.containment.expect_key_for_index(vi);
        //    let out_index = if let Ok(v) = self.result.get_vertex_mut(key)
        //    {
        //        v.add_parent(loc);
        //        v.vertex_index()
        //    }
        //    else
        //    {
        //        let mut builder = VertexDataBuilder::default();
        //        builder.width(vi.width());
        //        builder.key(key);
        //        let mut data = self.result.finish_vertex_builder(builder);
        //        data.add_parent(loc);

        //        // translate containment index to output index
        //        let out = if vi.width() > 1 {
        //            self.result.insert_vertex_data(data)
        //        } else {
        //            self.result.insert_token_data(*self.vocab.containment.expect_token_by_key(&key), data)
        //        }.vertex_index();

        //        if !self.ctx.labels.contains(&key) {
        //            self.ctx.labels.insert(key);
        //            // TODO: Rerun frequency pass for subgraph of key
        //        }
        //        out
        //    };
        //    self.result.expect_child_mut_at(loc).index = out_index;
        //}
        //let next = child_locations
        //    .clone()
        //    .into_iter()
        //    .flat_map(|(_, p)| p)
        //    .filter(|c| c.width() > 1)
        //    .map(|c|
        //        NGramId::new(
        //            self.vocab.get_vertex(&c).unwrap().data.vertex_key(),
        //            c.width(),
        //        )
        //    )
        //    .collect();
        let next = vec![];
        Ok(Some(next))
    }
    /// Print the scaffold's stage name to stdout.
    fn begin_run(&mut self) {
        tracing::info!("Accumulate Pass");
    }

    /// Attempt root string resolution, mark partitions status, and print the graph.
    fn finish_run(&mut self) -> RunResult<()> {
        self.vocab().roots.iter().for_each(|key| {
            let _ = self.result.vertex_key_string(key);
        });
        *self.status.pass_mut() = ProcessStatus::Partitions;
        tracing::debug!("{:#?}", &self.result);
        Ok(())
    }
}
