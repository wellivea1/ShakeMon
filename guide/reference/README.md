# Contract reference

[Guides](../README.md) · [Architecture](../architecture.md)

Use these pages when implementing a producer, reader or integration. The guide
pages explain workflows; versioned schema artifacts and Rust types define the
exact accepted fields and compatibility behavior.

## Client connection and private state

| Contract | Use it for |
| --- | --- |
| [Local client protocol v3](../../schemas/local-client/v3/README.md) | Current snapshots/deltas and the backend publication clock boundary |
| [Local client v2](../../schemas/local-client/v2/README.md) / [v1](../../schemas/local-client/v1/README.md) | Preserved earlier contracts and conformance vectors |
| [Signed local messages v1](../../schemas/local-client/signed-v1/README.md) | Optional development sender authentication and key pins |
| [Replay reconstruction v1](../../schemas/replay-reconstruction/v1/README.md) | Private development checkpoint and recovery rules |

## Live development products

| Contract | Use it for |
| --- | --- |
| [Recorded regional ingress v1](recorded-regional-ingress.md) | Network-free multi-connection/station processing of verified captures with explicit authored clocks |
| [Finite regional provider ingress v1](development-regional-ingress.md) | Pooled finite development connections, pinned metadata, bounded station workers and scoped failure |
| [Opt-in native working state](native-working-state.md) | Superseded metadata-group retirement, closed input frontiers and explicit restart limits |
| [Direct-motion nowcast v2](../../schemas/direct-motion-nowcast/v2/README.md) | Original station inputs, computation/publication boundaries and live leases |
| [Source revisions v3](../../schemas/source-revision/v3/README.md) | Development live source/arrival products and their validity |
| [Station health v4](../../schemas/development-station-health/v4/README.md) | Source-processing health, alongside optional motion and direct-field summaries |
| [Station health v3](../../schemas/development-station-health/v3/README.md) | Direct-field health |
| [Station health v2](../../schemas/development-station-health/v2/README.md) | Station-motion health |
| [Station health v1](../../schemas/development-station-health/v1/README.md) | Original station-processing health |

## Site references and later review

| Contract | Use it for |
| --- | --- |
| [Nominal-site arrivals v1](../../schemas/nominal-site-arrivals/v1/README.md) | Separate conditional P/S references at a saved nominal location |
| [Site policy evaluations v1](../../schemas/site-policy-evaluations/v1/README.md) | Recorded development policy evaluations |
| [Post-event station motion v1](../../schemas/post-event-station-motion/v1/README.md) | Review-only maxima over retained causal station windows |
| [Post-event site motion v1](../../schemas/post-event-site-motion/v1/README.md) | Separate later site-motion review products |

## Scientific configuration types

The [source-model guide](source-models.md) and
[station-motion guide](station-motion.md) explain the development assumptions.
For exact serialized source-scenario fields, read
[`source_prediction::FieldConfig`](../../crates/eew-products/src/source_prediction.rs)
and [`source_intensity::FieldConfig`](../../crates/eew-products/src/source_intensity.rs).

Released readers remain compatibility obligations. A new version must not
reinterpret immutable captures, original products or an older message under
its existing identity. No contract page by itself establishes scientific or
operational qualification.
