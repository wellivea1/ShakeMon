# ShakeMon guides

[← Back to ShakeMon](../README.md)

Start with the app, then go deeper when you need to. The guides distinguish the
authored demo, historical data and optional live development modes throughout.

## New to ShakeMon?

1. **[Run the local demo](getting-started.md).** Start the service and console;
   no provider account or waveform download is needed for the demo.
2. **[Take the console tour](console.md).** Find your way around the map,
   observations, waveforms, products and private sites.
3. **[Learn what the values mean](reading-the-data.md).** Understand motion,
   intensity, clocks, missing data and the limits of a research result.

## Choose a task

| Your task | Guide |
| --- | --- |
| Open permitted waveform data already on your machine | [Historical replay](historical-replay.md) |
| Make a short, explicitly configured provider capture | [Bounded live development](live-development.md) |
| Understand the Rust service, native client and research tools | [Architecture](architecture.md) |
| Make and check a contribution | [Development](development.md) |

## Go deeper

These references are for configuring or developing a particular capability.
You do not need to read them before trying the app.

| Reference | What it covers |
| --- | --- |
| [Station motion](reference/station-motion.md) | Finite-window PGA/PGV, causal conversion, development MMI, local fields and post-event review |
| [Source models](reference/source-models.md) | External/system pick tracks, source fitting, conditional arrivals, prediction and source MMI |
| [Local service and recovery](reference/local-service.md) | Local endpoints, development signing, private sites and replay checkpoints |
| [Retained ledgers](reference/ledgers.md) | Event/decision bookkeeping, inspection, reference verification and continuation |
| [UI captures](reference/ui-capture.md) | Native screenshots and explicitly scoped frame reports |
| [Contracts](reference/README.md) | Versioned schemas, compatibility and source definitions |

> [!NOTE]
> Examples containing names such as `PRIVATE_CONFIG` or `PRIVATE_ROOT` are
> templates. Replace them with your own permitted configuration and local paths.
> Development examples do not select a scientific model or enable warnings.

The [license](../LICENSE) and [notices](../NOTICE) apply to project-authored
material. Waveforms, metadata and other third-party inputs have separate rights.
