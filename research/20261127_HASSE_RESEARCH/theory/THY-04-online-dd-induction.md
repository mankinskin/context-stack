# THY-04 — Online induction and dD candidate search

## Definition

The author's 1D process is: match the largest known prefix at the current input position; append it to the current composition; probe its postfixes largest-first against remaining input; pull an existing maximal match out into a node if it gains a new context; stage new nodes; and dissolve a staged node when later extension leaves it in a single larger context [T8, L309–311](../../20261127_HASSE_CONVERSATION.md#L309). In dD, represent shapes and offsets as vectors, enumerate Pareto-maximal boxes at a corner, then probe positive-boundary/orthant sub-boxes [T8, L309–311](../../20261127_HASSE_CONVERSATION.md#L309).

## Argument

1. (analysis) The author's staging/settling behavior is semantically like the repo's provisional retention flow; repo read searches/inserts via `Response`, and `settle` removes staged composites with ≤1 parent occurrence [reader](../../../context-read/agents/plans/20261122_PLAN_POSITIONED_READER.md#L372-L379), [dissolve](../../../context-read/agents/plans/20261125_PLAN_DISSOLUTION.md#L201-L214).
2. (analysis) In 1D, match sizes are totally ordered; in 2D, a wide-short and narrow-tall match can be incomparable, so `largest` becomes a Pareto frontier, not a single maximum (CLM-17).
3. (analysis) In dD, an orthant postfix is any sub-box touching one or more positive faces; this gives a candidate family but not a completeness theorem (CLM-26).
4. (analysis) Occurrence inheritance is one-way: every M occurrence induces each contained postfix/slice at translated offset, but S may have additional occurrences (CLM-23).
5. (analysis) Apriori pruning on retained nodes is unsafe without proof: a larger candidate can exist while its small constituent fails the retention rule (CLM-22).

## Worked examples

### 1D `abcabca` per-symbol trace

The repository walkthrough gives the structural events [staging plan](../../../context-read/agents/plans/20261124_PLAN_STAGING_GRAPH.md#L142-L149) and final dissolution [plan](../../../context-read/agents/plans/20261125_PLAN_DISSOLUTION.md#L46-L52). (analysis) The table expands these events to one row per input symbol; a known-run query may read ahead, so symbols 4–5 do not commit a partial token.

| Input symbol # | Matched/extended token | Staged vertices after the committed event | Covers with offsets | `settle` |
|---:|---|---|---|---|
| 1 `a` | new atom `a` | root `a` (atom committed) | root: `a@0` | no staged composite to remove |
| 2 `b` | extend owned root to `ab` | `ab` | root: `a@0,b@1` | keeps root |
| 3 `c` | extend owned root to `abc` | `abc` | `abc: a@0,b@1,c@2` | keeps root |
| 4 `a` | begins known-run query for `abc` | unchanged until accepted prefix commits | `abc: a@0,b@1,c@2` | no edit yet |
| 5 `b` | query continues | unchanged | `abc: a@0,b@1,c@2` | no edit yet |
| 6 `c` | match `abc`; create root `abcabc` | `abc` and `abcabc` | `abc: a@0,b@1,c@2`; root: `abc@0,abc@3` | `abc` has 2 parent occurrences; keep |
| 7 `a` | postfix probe `[abc,a]` creates `abca`; extend root | before settle: staged `abc`, `abca`, `abcabca` | `abc: a@0,b@1,c@2`; `abca: abc@0,a@3`; root: `abca@0,abca@3` | `abc` has one parent occurrence in `abca`; dissolve; final `abca: a@0,b@1,c@2,a@3`; root unchanged |

The final oracle has atoms, input root and `abca`, but no `abc`; this matches the repo [v3 oracle](../../../ngrams/agents/plans/20261118_PLAN_POSITIONED_COMPOSITION_ORACLE.md#L133).
### 2D frontier, orthant probes, EMPTY and boundary

(analysis) Coordinates are `(x,y)` and shapes are `(width,height)`. Use corpus grids, rows separated by `/`: `G0=aaaaaa/aabcdy/aaefgz/aahiju/aaklmv/qrstwo`, `G1=aaaaa/aabcd` (5×2), and `G2=aa/aa/aa/aa/aa` (2×5). Pattern H at `G0@(0,0)` has shape 5×2 and occurs in G1; V has shape 2×5, all `a`, and occurs in G2. Larger boxes at that origin do not recur; the Pareto frontier is `{H,V}`. Smaller boxes at the same origin are contained by one frontier member.

| Candidate | Shape | Origin occurrences | Relation | Decision |
|---|---:|---|---|---|
| H | 5×2 | G0@(0,0), G1@(0,0) | not contained in V | keep |
| V | 2×5 | G0@(0,0), G2@(0,0) | not contained in H | keep |
| 2×2 origin block | 2×2 | contained by H and V | smaller than both | check overlap agreement |

The bottom-right cell of H at `(4,1)` is `d`; its orthant postfix touches both positive faces. The 2×2 corner join at `(4,1)` reads `d y / g z` from raw G0: `d` overlaps H, while `y`, `g`, and `z` are newly probed. A larger candidate may be accepted only after every uncovered cell is checked against raw input.

The conversation defines a dD postfix as any sub-box touching at least one positive face, probed largest-first beyond the match [T8, L336–342](../../20261127_HASSE_CONVERSATION.md#L336), and requires corner-join probes to cross already-covered cells while checking the raw grid [T8, L365–369](../../20261127_HASSE_CONVERSATION.md#L365). (analysis) Orthant postfix and corner join on a repeated 3×3 tile `T=abc/def/ghi`: corpus `G3=abcabc/defdef/ghighi` (6×3, T at `(0,0)` and `(3,0)`) plus `G4=ab/de`, `G5=bc/ef`, `G6=de/gh`, `G7=ef/hi`, so each 2×2 sub-box of T also occurs outside T. Coordinates below are inside T.

- `A=ab/de` is the 2×2 match at `(0,0)`. Its right orthant postfix is the 1×2 strip `b/e` at `(1,0)`; its lower cell `e` at `(1,1)` is the corner postfix touching both positive faces. Probe these beyond A while checking raw G3, not only retained nodes.
- `B=ef/hi` is the 2×2 match at `(1,1)`. It agrees with A on the shared corner cell `(1,1)=e`. A and B have the 3×3 bounding box `(0,0)…(2,2)` but cover 4+4−1=7 cells, meeting only at `(1,1)`; cells `(2,0)=c` and `(0,2)=g` need further child occurrences (or atoms).
- For the full 3×3 parent T, the four 2×2 boxes `ab/de@(0,0)`, `bc/ef@(1,0)`, `de/gh@(0,1)`, `ef/hi@(1,1)` cover all 9 cells: corners once, edge-centre cells `(1,0)`, `(0,1)`, `(2,1)`, `(1,2)` twice and `(1,1)` four times (4+8+4=16 cell incidences). None contains another. Under DEC-04/B, T and these four boxes are retained, sub-boxes of width or height 3 are not (each has a common one-cell extension in G3), and every other retained sub-box of T fits inside one of the four, so T's maximal cover is exactly these four positioned occurrences.

Reconstruction counts each shared cell once and stores every positioned occurrence. Exact equality on overlaps is mandatory: B is rejected if its top-left cell differs from A's bottom-right cell. Covered cells do not stop probing: the probe from `(1,1)` crosses a cell already covered by A.

For the face/EMPTY case, let `G1=aaEMPTY/aab` and `G2=aab/aaEMPTY` (each width 3, height 2). The repeated 2×2 fragment `aa/aa` begins at `(0,0)` in both. Its positive-x face slices are `[EMPTY,b]` and `[b,EMPTY]`; the negative-x and both y faces touch the grid boundary. With per-input boundary identities, all four signed contexts differ and the candidate passes the proposed face rule; a single `None` boundary value collapses those pairs. The full boundary calculation is in THY-05 and the code defect in CLM-25.
## Relation to the implementation

- The online reader keeps segments, root expansion and `insert_match`; search/insert crate placement is specified in [context-insert](../../../context-insert/README.md#L17-L26) and [context-read](../../../context-read/README.md#L3-L15).
- `GraphEdit::settle` uses candidates from edit records, not global semantic search [dissolution](../../../context-read/agents/plans/20261125_PLAN_DISSOLUTION.md#L201-L214).
- dD induction and corner/postfix search do not exist in current trace/search/insert/read crates.

## Verdict

The author's 1D algorithm is a requirement. dD frontier, orthant probes and largest-first ordering are hypotheses; prove completeness against an exhaustive oracle first. CLM-22–26/65.

## Used by

GOAL-01, GOAL-04, GOAL-05, GOAL-16.
