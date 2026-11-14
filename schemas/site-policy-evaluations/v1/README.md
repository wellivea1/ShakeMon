# Original replay policy evaluations /1

`eew.product.site-policy-evaluations/1` accompanies an evaluated development
`eew.product.site-policy-preview/1` in the existing `experimental_decision`
envelope kind. The released preview shape is unchanged. Both products are
admitted together within the existing byte and product limits; insufficient
capacity publishes a bounded refusal without adopting new decisions or bodies.

The active, nonexpiring companion binds the exact preview product ID, revision,
compact JSON payload SHA-256 and replay/UTC cut. Its stable product ID uses the
same policy authority. Every retained evaluation body hashes to an original
decision's `evaluation_sha256` and retains its profile hash, site identity and
revision, original parent and nominal-reference IDs/revisions/payload hashes,
score, units, unavailable reason, uncertainty and original clocks. Bodies must
match the decision's redacted target, evidence references and policy class.
The shared replay origin is checked without recomputing scores from later inputs.
The existing evaluation hash convention uses compact `serde_json` bytes of the
typed `PolicyEvaluation`, in its Rust field declaration order. The preview hash
uses the original `serde_json::Value` payload bytes. The [Rust reader](../../../crates/eew-backend/src/site/policy/preview/evaluations.rs)
checks both bindings; hashing a differently ordered JSON object is insufficient.

Only bodies referenced by the bounded 512-record history or 128 current episodes
are retained, at most 640. `missing_evaluation_sha256` accounts exactly for
referenced bodies that are unavailable after reading an older preview without a
companion. Later observations cannot fill an earlier missing body. History
pruning remains explicit in the preview's existing dropped-record count.

The reference client validates the companion before showing original scores,
clocks and references in the saved-site timeline. Missing, conflicting or corrupt
bodies are unavailable. Private replay reconstruction validates and restores the
original companion; legacy snapshots without it remain readable. Private-site
deletion resets mutable replay history and recovery state under existing controls.

These are experimental recorded replay evaluations. Hash binding does not provide
independent historical-command attestation, full site-geometry custody, durable
external alert delivery, calibrated policy or warning-time accuracy. The existing
recorded evidence class and clock boundary apply. Warning and protective-action
capabilities remain false. Post-event review cannot revise these original bodies.

Forward archive playback evaluates each same-time group containing a direct-motion
or source-prediction field revision, and services known lease deadlines. All bodies
at one instant form one canonical input state. Intermediate owner work and real
nominal-reference revisions share the existing publication transaction; only the
final preview and companion are published as a pair. Refusal adopts no intermediate
policy prefix. Rebinding unchanged scientific input at an arbitrary visited cut
cannot renew its lease or resurrect its terminal episode.

Rebind-only updates can still differ with navigation and consume bounded history
slots. The omitted-record count therefore does not describe a complete semantic
timeline. Rewind starts a fresh authority at its target; restoring a saved checkpoint
preserves its recorded evaluations without inventing earlier ones. Existing /1
readers and original records remain unchanged. Complete cross-navigation history
equivalence, time-boundary coverage and backward reconstruction remain open;
native-product replay equivalence alone cannot establish them.
