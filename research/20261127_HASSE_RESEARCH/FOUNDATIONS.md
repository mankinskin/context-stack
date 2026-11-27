# Shared Foundations, Theories, and Motivations

These ideas recur across the goals. The source conversation is [here](../20261127_HASSE_CONVERSATION.md); focused applications are in the [plans](plans/).

## 1. Partial orders and Hasse diagrams

For exact fragments, define \(A \preceq B\) when some valid occurrence of fragment \(A\) is contained in fragment \(B\). A Hasse diagram represents a partial order using cover edges rather than every transitive relation. In a finite poset, the cover relation is the transitive reduction of the order.

**Useful for:** removing redundant containment links while retaining reachability.

**Important distinction:** the poset relation is between fragment types/nodes. If \(A\) occurs twice in \(B\), the two offsets are distinct occurrence facts even when the node-level relation \(A \preceq B\) is a single relation. The implementation must preserve all offsets needed for reconstruction and context queries.

Spatial containment, “is a member of a class,” “is a specialization of,” and “satisfies a relation” are not automatically one partial order. A unified graph would need typed relations and a precise definition of which reachability queries may cross them.

## 2. Context closure and maximal repeats

The conversation motivates keeping a fragment when it occurs more than once and has diverse surrounding contexts. In 1D this is described using left/right contexts; for a \(d\)-dimensional box it suggests checking the \(2d\) neighboring faces.

This is a candidate closure rule, not a theorem as currently specified. Decide:

- whether context includes the entire neighboring face, a single adjacent symbol, or the full external frame;
- whether corpus boundaries count as a distinct context value;
- whether diversity is required on both sides of every axis or by a different condition;
- whether occurrences in different documents/corpora share a boundary context;
- whether “maximal” is local face-extension maximality or a formal closure property.

The exact rule belongs in the oracle specification before it is treated as an invariant. See [the literal plan](plans/02-literal-dag.md) and [the multidimensional plan](plans/03-multidimensional-induction.md).

## 3. Distributional semantics

The Distributional Hypothesis (“you shall know a word by the company it keeps”) motivates representing a fragment by contexts in which it occurs. The conversation extends this idea from words to arbitrary fragments and proposes inside (decomposition) and outside (surrounding-context) signatures.

This motivates a measurable experiment; it does not itself specify the semantics, clustering method, or generation algorithm. Recursive propagation can have fixed points, collapse to uninformative representations, or amplify noise. A proposed implementation needs bounded updates, a convergence/stopping condition, baselines, and held-out evaluation.

## 4. Formal Concept Analysis (FCA)

Given a formal context (objects, attributes, incidence), FCA defines a concept by an extent (objects sharing attributes) and an intent (attributes shared by those objects). The concepts form a concept lattice under a well-defined inclusion order.

**Mapping proposed in the conversation:** fillers/fragments are objects; exact frames or contexts are attributes. FCA can therefore produce exact classes of fillers sharing frames.

**Limits:** FCA requires an exact incidence relation. Replacing exact incidence with a similarity threshold changes the mathematical object. Concept lattices can be large—potentially exponential in the input context—so frequency thresholds do not by themselves prove compactness. A concept lattice also does not automatically merge with spatial containment into one order.

## 5. Typed slots and relational constraints

A slot is a variable place in a template. A type/class restricts the allowed fillers for one slot. A relation restricts combinations of values across multiple slots (for example, valid country/capital pairs). Repeated variable IDs can express equality/coreference constraints.

This distinguishes:

- **unary constraint:** a slot can take values in a class;
- **n-ary constraint:** a tuple of slots must appear in an allowed relation;
- **composition:** a template places fragments/slots in a sequence or geometry;
- **binding:** an environment records selected values during generation or matching.

The conversation’s “port wiring” is a plausible parameter adapter between local slot names, but its direction, partial mappings, fixed values, and behavior on overlapping children must be formally specified. See [the relation plan](plans/05-relations-and-slots.md).

## 6. Grammar compression and NP-hardness

The conversation uses grammar induction and smallest-grammar problems to explain why selecting one globally optimal decomposition may be hard. This is separate from constructing an exact index or enumerating a defined set of fragments.

Before using NP-hardness to motivate an implementation, define the optimization problem: input, feasible solutions, objective, and decision version. A reduction for smallest grammar does not automatically prove that online induction, Hasse construction, or a proposed interval-cover problem is NP-hard. In particular, the conversation’s “cover a sequence with overlapping intervals is Set Cover” assertion needs correction or a specific reduction; interval covering has special structure.

Likewise, an \(O(N)\) bound for CDAWG states does not prove an \(O(N)\) bound for a different graph containing all chosen fragments and occurrence-offset cover edges. Complexity claims must be derived for the exact representation and closure rule.

## 7. Multidimensional matching

The suggested generalization uses shape vectors, offset vectors, hyperrectangle containment, and Pareto-maximal matches. Unlike 1D, match sizes are partially ordered: a wide-short match and a narrow-tall match can both be maximal. A correct discovery procedure must preserve the whole frontier.

The “all \(2d\) faces must vary” condition and the “maximal children cover every cell” condition are separate proposed invariants. Neither follows from the Hasse property alone. A small exhaustive oracle is the appropriate first validation.

## 8. GPU data parallelism

Hashing, sorting, exact candidate comparison, and face-context aggregation can be parallelized. A hash is a candidate filter, not proof of equality; exact verification is required. Dynamic graph mutation, transitive reduction, and staged dissolution are better left on a CPU until a different parallel update model is proven correct.

The hybrid architecture is a performance hypothesis. Measure end-to-end throughput, transfer costs, candidate explosion, and memory use against the correct CPU baseline. See [the parallel plan](plans/09-parallel-induction.md).

## 9. Related structures and algorithms mentioned

These are useful comparison points or vocabulary from the conversation, not proof that the proposed Hasse graph is equivalent to them.

| Structure or method | Potential use in this research | Caution |
| --- | --- | --- |
| Suffix trees/arrays, suffix automata, CDAWGs, Infini-gram | Compare exact substring indexing, occurrence queries, and memory/query costs for the 1D literal baseline. | They store different invariants; compare operations and measurements, not names or asymptotic bounds alone. |
| Closed substrings/maximal repeats; grammar compression, Sequitur, BPE, Lempel-Ziv, MDL | Clarify candidate definitions and compare a full fragment index with a selected compressed grammar. | “Closed,” “maximal,” and “optimal grammar” have distinct formal meanings; the conversation’s equivalences need verification. |
| Distributional Lattice Grammars, ADIOS, inside-outside methods, PageRank/GNN-style propagation | Inform experiments on context-derived classes, parsing, and recursive representations. | They use different learning objectives and structures; analogy is not an implementation recipe. |
| FCA algorithms such as NextClosure/In-Close | Construct or oracle-check exact extent/intent concepts. | Exact incidence may create a large concept lattice; fuzzy similarity is a separate design. |
| LCE, rolling hashes, Zobrist hashes, radix sorting | Generate and group candidate matches in a parallel implementation. | Hashes can collide; exact comparison and oracle equality are still required. |
| SVO/SVDAG, symmetry-aware voxel DAGs, BVH/BLAS-TLAS, brick maps, 3D DDA, mesh instancing | Candidate export/runtime representations for the voxel branch. | They solve different traversal/rendering workloads; benchmark the compiled result. |
| Wave Function Collapse | Inspiration for applying local compatibility constraints during 3D generation. | A corpus fragment graph does not automatically provide WFC’s constraint model or guarantee global completion. |
| Bitboards, alpha-beta, MCTS, tablebases | Chess legality, search, and baselines around graph-derived pattern features. | Learned motifs alone do not ensure legal moves or tactical strength. |

## 10. Evidence labels used in this package

- **Established concept:** a known mathematical/computational construct, such as finite-poset transitive reduction or FCA.
- **Proposed invariant:** a rule stated in the conversation but not proved for this graph.
- **Empirical hypothesis:** a performance or quality claim requiring experiments.
- **Unresolved design:** multiple materially different choices remain open.

These labels prevent a speculative chatbot answer from being mistaken for a validated result.
