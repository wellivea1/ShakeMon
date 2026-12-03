# ShakeMon guides

[Back to ShakeMon](../README.md)

<a id="new-to-shakemon"></a>
<a id="choose-a-task"></a>

Start the local service, open the native console and choose a starting layout. **Map + alert** can be your permanent home. Opening another view leaves the saved choice intact. [First run](getting-started.md)

| Starting layout | Read this when you want to… |
| --- | --- |
| **Map + alert** · Personal | Understand a quiet card, a decision revision or a lost connection. [Use the watch map](console.md#watch-map) |
| **Station explorer** · Citizen scientist | Inspect the station and components behind a measurement, identify missing samples or open a permitted recording. [Explore stations](console.md#station-explorer) · [Historical replay](historical-replay.md) |
| **Network monitor** · Professional | Link original traces, an event revision, its geographic field and available site references. [Monitor the network](console.md#network-monitor) · [Source models](reference/source-models.md) |

## Implementation priorities

Reliable map and alert behavior depends on usable station data. The parity assessment identifies what works, where evidence is missing, and how to test updates, loss and recovery on the personal map. [GlobalQuake parity](operator-parity.md)

<a id="go-deeper"></a>

## Technical guides

| Subject | Guide |
| --- | --- |
| Measurements, intensity, age and uncertainty | [Reading the data](reading-the-data.md) · [Station motion](reference/station-motion.md) |
| Local service, private monitored sites and recovery | [Local service](reference/local-service.md) · [Retained ledgers](reference/ledgers.md) |
| Permitted live acquisition and recorded regional input | [Bounded live development](live-development.md) · [Recorded regional ingress](reference/recorded-regional-ingress.md) |
| Visual design, native captures and performance measurements | [Design language](design-language.md) · [UI captures](reference/ui-capture.md) |
| Windows package and region selection | [Install the Windows tester](windows-install.md) · [GUI installer and personal test setup](windows-gui-installer.md) · [Developer test candidate](windows-test-release.md) |
| Packages, protocol and contribution checks | [Architecture](architecture.md) · [Contracts](reference/README.md) · [Development](development.md) |

Examples with names such as `PRIVATE_CONFIG` require your own permitted configuration and local paths. Waveforms and metadata retain their original terms. [License](../LICENSE) · [Notices](../NOTICE)
