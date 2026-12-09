# ShakeMon Windows developer test candidate

[ShakeMon guides](README.md) · [Desktop design](design-language.md) · [Local service](reference/local-service.md)

The [branded GUI installer and personal test setup design](windows-gui-installer.md) specifies the full Windows wizard and the first-run flow inside ShakeMon. This guide records the offline developer rehearsal and its evidence.

The first package targets local Windows x64 testing. It pairs the ShakeMon
console with its exact daemon build and includes two offline station replays.
A tester can choose a region and examine the station data or stay on the quiet
Map + alert layout with one local card. The package is for offline research.
Public warning delivery and automated protective action remain disabled.

## Bundled regions

| Region | Bundled for offline testing | Live provisioning |
| --- | --- | --- |
| Southern California | Three authored stations. Each has HHE, HHN and HHZ at 100 Hz for 12 seconds. | The SCEDC/EarthScope development paths require an applicable grant and exact provider and source configuration. |
| Metropolitan France | A different set of three authored stations with the same component and replay contract. | The EPOS-France transfer path requires its own authorization and a current availability check. |

The replays use project-authored miniSEED and StationXML with relative,
SHA-256-pinned file references in the existing historical descriptor /2.
The catalog binds each region to a session and nine full channel IDs.
The selected descriptor and daemon supply the sample and replay clocks.
The package allowlist holds binaries, authored fixtures, launcher and release
metadata. Credentials, live capture grants, private recordings and saved
locations belong to separately provisioned state. Use the
[bounded development workflow](live-development.md) for any permitted live test.

## Region selection and the quiet map

~~~text
ShakeMon                                   Offline test
Choose a region
(o) Southern California                  3 authored stations
( ) Metropolitan France                  3 authored stations

Starting layout
[Map + alert]  [Station explorer]  [Network monitor]
                                         [Open offline replay]
~~~

The rehearsal selects a region in the launcher. The launcher passes the
selected descriptor through the existing
[console session argument](historical-replay.md#open-a-local-session).
The installed console's own startup layout remains a separate choice.
The desktop flow opens the same admitted session in all three layouts. Start
the paired console with `--bundled-regions ABSOLUTE_CATALOG_PATH CATALOG_SHA256`
to offer the staged recordings in first-run setup, in **Change region…** under
Watch **Details**, and in the analytical **Tools** menu. Use the catalog digest
from the staged package manifest. The daemon verifies the descriptor digest
before replacing the open session. The console remembers a region after its
command completes and the new coherent session matches the original pin.

~~~text
ShakeMon                           Offline replay · Metropolitan France

                     Map fitted to admitted stations

[Shaking alerts unavailable]
 Offline station replay · 3 authored stations
 [Details]                         Details → Change region · Station feeds
~~~

Fit the camera from the admitted extent or station positions. A camera move
changes the viewport. The selected feed changes only on a confirmed session
transition. Preserve the layout and any saved locations. A site outside the
active feed's scope shows unavailable local input. Keep its earlier assessment
available as history. Station Details shows the actual feed, full channel IDs,
sample and replay clocks, and current availability.

| State | Readout and behavior |
| --- | --- |
| First launch | Show **Opening offline replay** until the matching coherent session is current. Keep the candidate region in the picker. |
| Switch pending | Keep the previous map with its original region label. Withhold current alert state while the new cut is being admitted. Let the user leave the picker and see that verification is pending. |
| Switch confirmed | Bind the command to its expected service, prior epoch and requested session. Update region, map fit, roster, source and Watch together after matching completion and a coherent new snapshot. Delayed cuts from a prior epoch stay historical. Save the new region preference at this point. |
| Slow verification | Keep tracking the submitted command. Hold the previous map and show **Still verifying the recording** until the command completes or the connection is lost. |
| Refusal, loss or mismatch | Explain the failure and obtain a current cut. A new connection cancels any unfinished pinned preparation. Display the actual admitted session when ready. Withhold current numeric products until the clock and connection are established. |
| Replay current | Identify **Offline station replay**. Use **Shaking alerts unavailable** when the pack has no assessment for the location. An evaluated quiet interval has its own decision state. |

Use native labelled choices with visible focus and selection. Tab reaches
Region, Layout and Open. The arrow keys move within each choice group.
Escape closes an unsubmitted choice or the Details dialog and restores focus.
Announce the verified source and region on success. Keep the refusal in the
dialog until a retry or dismissal. At 640 × 420, keep the primary action
visible and let the roster scroll.

## Package and process ownership

The rehearsal uses a ZIP with a PowerShell 7 staging installer, the paired
executables, the region packs, license and notices, a member manifest and build
provenance. Check the ZIP hash against the release receipt and pass the recorded
manifest SHA-256 to setup. Setup checks the original payload, the catalog's
descriptor links and the staged bytes, then exposes a new version directory.
Preferences and run logs live outside it.

The launcher checks the installed binary pair and waits for a unique local
named pipe before starting the console. The launcher owns both processes.
Closing the console leaves the daemon running until the launcher is stopped.
The test uses the daemon's session-only registry. Production lifecycle work
needs an orderly stop that can drain durable writes, current-user access
controls on the pipe and verification of the intended peer.

For the registered desktop installer, use a standard per-user Windows
Installer package with one Start menu entry. Stage binary and feed updates
together. Confirm the new version opens a usable region before promotion, and
keep the previous verified version for rollback. Uninstall removes programs
and shortcuts. Preserve user-owned preferences and research data by default.
Give the user a separate explicit data-deletion action.
[Windows Installer installation context](https://learn.microsoft.com/en-us/windows/win32/msi/installation-context)

## Acceptance for a wider test release

| Check | Required evidence |
| --- | --- |
| Clean install | As a standard user on a clean Windows x64 host with Rust absent and networking disabled, verify installer hash, package contents, signed publisher, permissions and launch. Record OS, GPU, toolchain, source tree and lockfile. Check prerequisite behavior. |
| Region and station readback | Open both packs over ordinary local IPC. Match the region and session, all nine full channel IDs, sample timestamps and data in each pack. Verify actual selection at launch, then native in-session switching while paused and while playing. |
| Failure and recovery | Test damaged descriptors and files, a timed-out open, delayed prior cuts, loss and daemon restart. Assert current source, region, status and preference through each transition. Exercise the per-user endpoint with another local account. |
| Upgrade and uninstall | Exercise repair, failed promotion, rollback and uninstall with a running daemon. Verify versioned programs, shortcuts, local preferences and retained evidence independently. |
| Native interaction | Exercise keyboard and a real screen reader, high contrast, native display scaling and the minimum window. Verify the single-card home through loss and reconnect. |
| Publication | Freeze the actual integrated candidate and run the applicable aggregate, scientific and operational gates. Review corresponding source, licenses, notices, SBOM, provenance, platform checks, publisher signing, feed rights and publication scope. |

The rehearsal supplies local install and native launch evidence on the build
host. Registered installation, native in-app switching, real assistive
technology, clean-host and provider qualification remain separate acceptance
items. Geographic and warning accuracy require independent scientific evidence.
