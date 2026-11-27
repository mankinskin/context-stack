# THY-06 — Inside/outside signatures and distributional semantics

## Definition

(analysis) For node `x`, its **inside** is its canonical child composition; its **outside** is the set or multiset of parent occurrence contexts `(parent, offset)`. An exact outside signature is equality of these contexts; a distributional signature is a weighted feature vector over contexts. Similarity of distributions is not equality, membership, or automatically a partial order.

## Argument

1. The conversation proposes recursively deriving fragment meaning from contexts and splitting inside from outside signatures [T2, L61–89](../../20261127_HASSE_CONVERSATION.md#L61).
2. If parent and child signatures recursively depend on each other, updates are a fixed-point problem; damping or spectral methods are proposals, not proven necessary or sufficient (CLM-44).
3. Exact FCA over a finite incidence relation yields formal closed sets; soft clustering requires a metric, threshold and evaluation set (THY-07).
4. A shared context may support a class but does not guarantee semantic synonymy. Store evidence and weights separately from literal structure. (analysis)

## Worked examples

(analysis) The miniature corpus below computes exact and partial context signatures.

(analysis) Corpus contexts: `the cat sleeps`, `the dog sleeps`, `feed the cat`, `feed the dog`.

| Node | Outside features | Exact overlap | Interpretation |
|---|---|---|---|
| `cat` | `the _ sleeps`, `feed the _` | both frames | shares two exact contexts with `dog` |
| `dog` | `the _ sleeps`, `feed the _` | both frames | candidate class member, not proof of semantic equivalence |
| `Tokyo` | `traveled to _`, `_ Japan` | only broad first frame with `Berlin` | partial compatibility; Japan-specific context narrows the candidate |

An inside feature for `cat` is its literal subfragments; outside features are the frames. A weighted version can attach counts to frame features, but a newly composed sentence still needs truth validation.

## Relation to the implementation

- Current `Navigate` and `GraphRead` expose structural parent occurrences and positions; production model deliberately has no content-keyed composite index [binding rules](../../../context-trace/src/positioned/model/vertex.rs#L39-L47).
- Search and tracing are in `context-search`, mutations in `context-insert`; semantics should be a separate crate/sidecar, not added to trace storage [root map](../../../README.md#L46-L46).
- Distributional vectors/fixed-point updates do not exist in the repo.

## Verdict

Inside/outside is a useful organizational split. Recursive propagation and long-range coherence are plausible experiments; exact context equality, FCA and similarity must remain distinct. CLM-39/40/44/46.

## Used by

GOAL-07, GOAL-10, GOAL-12.
