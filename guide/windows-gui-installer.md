# ShakeMon GUI installer and personal test setup

[Install the Windows tester](windows-install.md) · [Windows developer rehearsal](windows-test-release.md) · [Desktop design language](design-language.md) · [Local service](reference/local-service.md)

The Windows tester MSI opens a per-user setup wizard. It shows the version and
folder, asks for confirmation before installing, and reports progress and
completion. **Finish** can open ShakeMon. Rerunning the same MSI offers
**Repair** and **Remove**. [Tester installation](windows-install.md)

The proposed Windows x64 installer opens a branded, per-user wizard from `ShakeMon-Setup-x64.exe`. A clean installation includes the desktop console, its paired background daemon and two offline station replays. **Finish** can open ShakeMon, where the user chooses a region and can set up personal live test alerts. **Map + alert** is the default starting layout.

## Installer screens

Use the original outlined wordmark on the welcome panel and the three-trace mark in the window title, taskbar and registered app icon. Use the desktop sage panels, teal accent, Inter controls and JetBrains Mono paths. Use native controls, keyboard focus and the system High Contrast palette. The welcome panel may use the same neutral cartography as the app. Reserve scientific and alert colors for actual status and data. [Identity and palette](design-language.md#identity)

| Screen | Content and actions | Result |
| --- | --- | --- |
| Welcome | **Welcome to ShakeMon**, current-user install, and the two included station replays. **Next**, **Cancel**. | Leave region and alert choices for first run. |
| Installation folder | Current-user program destination. Default to `%LOCALAPPDATA%\Programs\ShakeMon`. **Browse…**, **Back**, **Next**, **Cancel**. | Check rights, destination safety and the actual space requirement. Keep a validation error next to the field. |
| Review | Show install scope, destination, the two bundled recordings and Start menu registration. **Install**, **Back**, **Cancel**. | Begin one transaction for the paired runtime and offline data. |
| Progress | Show the current phase and measured progress where available. **Cancel** when the transaction can respond safely. | Check the publisher and payload, stage files, apply registration and verify the resulting installation. Report rollback progress after cancellation or failure. |
| Finish | Show **ShakeMon is ready** after install verification. **Start ShakeMon** is selected by default. | Exit the installer after the launch request. If launch fails, offer **Retry launch** and the local diagnostic location. The installed program can also open from Start. |
| Upgrade | Show the installed and incoming versions. Request an orderly stop if the local runtime is busy. | Stage the new CLI, daemon, console and records together. Preserve the prior usable launch target until the new pair is verified. Report whether rollback restored it. |
| Repair | Accessible from a rerun or Windows app maintenance. Show the installation and the files being checked. | Restore the same version from its verified installer. Preserve settings and user recordings. |
| Remove | Confirm app, bundled records and shortcuts to be removed. Explain that settings, local sites and user recordings stay on this device. | Drain and stop the owned runtime before removal. A separate explicit data-deletion flow can list what it will delete and allow cancellation. |

The error screen names the failed phase and provides the next action. Signature or integrity failure stops before mutation. A locked runtime or an unwritable destination returns to an actionable choice. Rollback failure reports the filesystem state and diagnostic location from the installer. State readbacks after success or failure determine the visible launch actions.

Give initial installation, maintenance and rollback their own phase labels. During a non-cancellable commit, explain that the operation is finishing and keep the window open. After repair or rollback, launch the previously saved layout and session after re-verifying that session. A new installation opens first-run setup.

### Windows handoff

Use a signed WiX Burn bundle with a fixed per-user Windows Installer payload and a branded native bootstrapper application. The bootstrapper owns the wizard and reports the installer transaction. Include the paired daemon and console, the packaged launcher, exact replay catalog, licenses, notices and build provenance. Keep mutable site, preference, capture and journal data under the current user's ShakeMon data directory. The launcher starts the verified pair and checks the owned daemon's readiness before opening the console. Installer qualification requires [Windows pipe isolation](#windows-pipe-isolation). The daemon owns scientific input, policy and recovery. [WiX bundles and native bootstrapper applications](https://docs.firegiant.com/wix/tools/burn/) · [Per-user installation](https://learn.microsoft.com/en-us/windows/win32/msi/installation-context) · [Verified signed installation](https://learn.microsoft.com/en-us/windows/win32/msi/authoring-a-fully-verified-signed-installation) · [Windows Installer rollback](https://learn.microsoft.com/en-us/windows/win32/msi/rollback-installation)

Closing the map leaves the managed daemon able to finish and persist local processing. The installer and app use an orderly stop for upgrade, repair and remove, with a bounded wait and a retry or exit when ownership cannot be verified. Only an explicit in-app preference can enable launch at sign-in. The install transaction works offline and carries no provider credentials, private locations or retained provider recordings.

### Prepare the native installer payload

Use Python 3.11 or later on the packaging host to stage a verified developer
rehearsal. Supply both SHA-256 pins from its existing artifact receipt.

```powershell
python tools/stage-windows-runtime.py VERIFIED_ZIP FRESH_STAGE `
    --archive-sha256 ZIP_SHA256 --manifest-sha256 MANIFEST_SHA256
```

The stage's `payload` directory supplies the paired x64 binaries, licenses,
notices, original build provenance and both authored offline packs to the MSI
authoring step. Resolve names relative to that directory using
`payload/package-manifest.json`. Staging checks that the viewport contains every
listed station and that each position matches the bundled StationXML for all
three channels. The separate `stage-receipt.json` binds this inventory to the
original rehearsal ZIP and manifest. The developer setup and
launcher scripts are excluded from the payload. The WiX bundle, publisher
signing and clean-user installation checks remain pending.

### Build the offline launcher

Use CMake and the Windows x64 MSVC toolchain on the packaging host. Use
the same independently verified ZIP and manifest digests used for staging.
To add the launcher during staging, also supply the staged manifest digest
from the verified picker-compatible pair's receipt.

```powershell
python tools/stage-windows-runtime.py VERIFIED_ZIP FRESH_STAGE `
    --archive-sha256 ZIP_SHA256 --manifest-sha256 MANIFEST_SHA256 `
    --build-offline-launcher PICKER_STAGE_SHA256
```

The stager matches `PICKER_STAGE_SHA256` before invoking CMake. It places
`payload/ShakeMon.exe` beside the exact binaries and catalog.
`launcher-receipt.json` records its SHA-256 and binds it to the unchanged
`stage-receipt.json` and payload manifest. No compiler outputs are kept
in the stage. A failed launcher build leaves the destination absent.

For a separate launcher build, use the staged manifest digest from the
independently verified stage receipt.

```powershell
cmake -S tools/windows-offline-launcher -B LAUNCHER_BUILD -G "Visual Studio 17 2022" -A x64 `
    -DSHAKEMON_STAGED_MANIFEST=PAYLOAD/package-manifest.json `
    -DSHAKEMON_STAGED_MANIFEST_SHA256=STAGED_MANIFEST_SHA256
cmake --build LAUNCHER_BUILD --config Release
```

Put the resulting `ShakeMon.exe` beside the staged manifest, paired binaries
and catalog. `ShakeMon.exe --check-payload` verifies those installed bytes
without opening a window or starting the pair. Opening `ShakeMon.exe` starts
the offline daemon and verifies that its owned process is serving the new
local pipe before opening the console. The console receives the absolute
catalog path and its original digest. The console starts without a
terminal window. While the owner runs, ShakeMon shows an icon in the
notification area. Its menu opens the map or quits ShakeMon, which stops
the service the same way as `--stop`. Closing the console leaves the
daemon available and, once per session, says so in a notification.
Opening `ShakeMon.exe` again uses the same owner for that Windows user,
session and version directory and brings an open map to the front.
`ShakeMon.exe --stop` terminates that owner's offline process group.

An offline rehearsal stage compiles an offline-only launcher. A bounded
regional development tester stage also starts the offline service and opens
the map immediately. The paired daemon checks the saved live preference and
prepares the supported station metadata in a separate process. An eligible
live service replaces the offline service at the same local endpoint with a
fresh service identity. Stop requests drain the service before a switch.
If live preparation or startup fails, the map explains the offline state
and offers a retry.

Include the original `payload/package-manifest.json` and the separately
receipted `payload/ShakeMon.exe` alongside the manifest's 28 listed members.
The launcher embeds the exact manifest, daemon, console and catalog pins.
`--check-payload` checks those four files. Verify the remaining members and
the publisher through the package.

Finalize any signing of the daemon and console executables before generating
the payload manifest and building the matching launcher. Signing the launcher
changes its SHA-256. Record the final launcher digest in the release inventory.

### Windows pipe isolation

Developer-host runs verified same-user console close and reopen, explicit stop,
and cleanup after the launcher exits forcibly. The launcher keys its owner
mutex and reopen and stop events to the user SID and canonical version
directory in the Windows session namespace. Their ACL grants access to the
owning user and LocalSystem. The launcher's readiness probe checks the daemon
PID, then the console opens its own connection. [Launcher source](../tools/windows-offline-launcher/launcher.cpp) · [Windows kernel object namespaces](https://learn.microsoft.com/en-us/windows/win32/termserv/kernel-object-namespaces)

The daemon creates the first and replacement pipe instances with an explicit
ACL granting access to its process user and LocalSystem. It rejects remote
clients and stops on descriptor, initial bind or replacement failure. The
client hello checks protocol compatibility after Windows admits a connection.
The developer-host lifecycle runs predate the daemon ACL. Cross-account
installation acceptance remains open.
[Daemon endpoint](../apps/eewd/src/serve.rs) · [Client admission](../crates/eew-backend/src/session/owned.rs) · [Windows named-pipe security](https://learn.microsoft.com/en-us/windows/win32/ipc/named-pipe-security-and-access-rights)

Use two authorized, non-elevated Windows accounts on a clean host with the
exact candidate and its bundled authored replay.

1. Under account A, start the exact candidate daemon with `--serve` and a
   fresh local `--endpoint`. Record its PID and confirm the initial listener
   is available without opening the pipe. Run the initial access checks,
   then open the bundled authored replay in the console. Close the console
   and repeat the access checks on the available replacement listener before
   reopening it.
2. Under account B, check read-only and ordinary read/write opens against
   each of those exact live test instances. Require `ERROR_ACCESS_DENIED`
   before the protocol hello. A busy or missing pipe leaves the case unverified.
3. Reopen A's console and verify it receives the original replay from the
   same daemon PID. Exercise the normal launcher separately because its
   readiness probe consumes the initial listener. Start and stop B's own
   launcher and verify that A's daemon and replay remain current.

### Build the per-user MSI

Use the staged launcher and its independently recorded receipt SHA-256.
Use a new three-part Windows Installer version for each candidate.
Install the WixToolset.UI extension that matches the packaging host's WiX
version. The wizard build has been exercised with WiX 7.0.1.

```powershell
wix extension add -g WixToolset.UI.wixext/7.0.1

python tools/build-windows-msi.py FRESH_STAGE FRESH_MSI_OUTPUT `
    --launcher-receipt-sha256 LAUNCHER_RECEIPT_SHA256 `
    --version 0.1.1 --wix PATH_TO_WIX_EXE
```

This builds the unsigned `ShakeMon-x64.msi` and its `msi-build-receipt.json`.
The builder checks the pinned receipt chain and snapshots the verified files
before WiX reads them. Standard Windows Installer validation runs before the
output appears. The receipt identifies the wizard authoring and WiX UI
extension used for the build.

The MSI installs the paired runtime, both offline replays and the icon under
`Versions\VERSION` in the program directory. The default program directory
is `%LOCALAPPDATA%\Programs\ShakeMon`. The bootstrapper can pass a validated
program directory through `SHAKEMON_TARGET_FOLDER`. Each version has its own
files, Windows Installer identity and registration under
`HKCU\Software\ShakeMon\Installer\Versions\VERSION`. A second package
with the same version is refused. Repair and removal use that version's
registered directory. Settings and user recordings live outside the installer
inventory. A bounded regional development tester registers one versioned
Start menu entry. The offline rehearsal MSI leaves Start menu shortcuts to
the separate activation tool.

The Windows rehearsal stages two versions and uses the native shortcut
helper to switch a test link with one move in the same directory. It
exercises the installed files, registration and link independently. The
release launcher needs a stable program path for the Start menu and copies of
the shortcut pinned elsewhere. The installer can use the same helper to
publish or repair the branded link to that stable launcher.

The signed bootstrapper will hold current-user installer ownership from the
first state read through activation. It stages the incoming version while the
prior one is available. Its active installation record binds the program
directory, version, MSI product and verified inventory. The stable launcher
reads and verifies that record before starting a version. The installed
inventory must match a publisher-verified manifest bound to the bundle.
Sign the runtime binaries before hashing them into the stage. Build the
launcher from those file identities, sign it, and bind its final bytes,
the replay files and the MSI to the release manifest. Verify the publisher
and signing policy before staging. [WiX signing](https://docs.firegiant.com/wix/tools/signing/)

Keep the previous bundle registration and runtime throughout incoming
verification and readiness checks. Switch the active installation record in
one operation after the verified successor is ready. If readiness requires
stopping the prior runtime first, restore it on failure and report whether it
resumed. Retiring the former bundle is a separate, version-scoped step.
Defer Burn's related-bundle removal during staging. Only the confirmed
successor can authorize retirement of the prior version. Keep the distinct
runtime packages out of the release's Apps & Features listing and make
maintenance available from the branded bundle.

On restart, match the active record to the registered MSI and verified files.
Repair a missing or modified shortcut using that verified installation.
An interrupted stage remains available for retry or removal. When the active
installation cannot be verified, offer repair choices for verified installed
packages and leave both versions available for recovery.

| Recovery state | Installer text and available action |
| --- | --- |
| Staging or signature check failed and the current version is verified | **Update didn't finish**. Show the verified current version and whether it is running. Offer **Open current version** and **Details**. |
| The owned runtime did not stop | **ShakeMon is still running**. Keep the current version selected. Offer **Retry** after the owner can respond. |
| The new version failed its readiness check after the previous runtime stopped | **The new version didn't start**. Verify the previous version, restart it if the installer stopped it, and show whether monitoring resumed. Offer **Open current version** when its launch target is verified. |
| The active record or installation is inconsistent | **Installation needs repair**. Offer **Details** and repair choices for verified packages. Announce the state and focus the next available action. |
| The new version is ready and cleanup of the previous version failed | **ShakeMon is ready**. Show the active version and offer **Retry removing the previous version**. |

Keep the diagnostic code and log location copyable in **Details**. A retry
revalidates the active record, MSI identity and program directory before it
acts. State the actual replay or live-test mode in the launched app.

An authored major-upgrade fault restored files but left incorrect Windows
Installer registration with both standard removal schedules tested. The
version-specific MSI keeps the previous installation out of the incoming
transaction.

This build is an input to the signed GUI bundle. The signed installer still
needs a publisher trust anchor, pipe access verification from another local
account, and clean-user installation and recovery checks.

## First run inside ShakeMon

The staged offline picker is available through the paired console's
[`--bundled-regions` launch arguments](windows-test-release.md#region-selection-and-the-quiet-map).
The catalog pin comes from the staged manifest. A region switch brings over
the verified replay and its station identities. **Change region…** also opens
the picker from Watch **Details** and the analytical **Tools** menu.

Keep the setup sheet above the map, at the upper right on wide windows. The lower-left Watch card gives way to the top band during an active alert or preview. **Use map + alert now** saves the personal layout. **Set up monitoring…** lets the user select a startup region, review its feed, or explicitly open either bundled replay. Station explorer and Network monitor use the same admitted region and source. [First-run and workspace rules](design-language.md#first-launch-and-startup-layout)

| Step | User-facing controls | Service and state checks |
| --- | --- | --- |
| Region | **Southern California** and **Metropolitan France**. Each card shows **Offline replay included**. **Continue** or **Use offline replay**. | Use the admitted extent, source and complete station identities. Bundled offline files are authored and carry a replay clock. |
| Mode | **Open station replay** or **Set up personal test alerts**. The user can defer setup. | Personal test mode uses a configured local live-shadow session. Show live profile availability separately from access to each replay. |
| Live feed | **Choose a live feed** lists profiles provisioned for the selected region. Show the profile name and the kind of test decision it supports. A profile awaiting verification reads **Awaiting verification for this build** and is unavailable to enable. Offer the offline recording when live setup is unavailable. | Resolve profile, provider configuration, allowed scope and local policy from the existing service. An entry in the offline catalog supplies an offline session only. The current live cut establishes availability. |
| Monitored site | **Set your location…**: search the bundled place names offline, **Choose on map**, or enter coordinates; review the private local save. [Set your location](console.md#set-your-location) | Reuse the existing site registry, revision and profile. An out-of-scope site needs a supported site or region. A refusal leaves the prior site valid for its prior scope. |
| Feed checks | Show the test feed profile and one row each for connection, eligible receipts, clock quality and applicable local policy. **Check again** or **Open offline replay** when unavailable. | Use one current coherent cut. Distinguish no configured profile, feed connection loss, unusable or stale data, unavailable clock and unavailable policy. Show the original sample time and receipt age in Details. |
| Review local alerts | Review the site, the observed or conditional basis supported by the active profile and the in-app presentation. Offer **Try a display test** and **Enable personal test alerts**. | Display the test in a clearly labelled sample card in the sheet. The current Watch card stays visible. A real alert closes the display test. The sample never enters policy or decision history. Enabling binds the site and eligible policy to Watch. The current cut determines the next state. |
| Watch | Single card with source, local state and **Details**. Include **Review alert setup…**, **Change region…** and **Startup layout…** in Details and the analytical Tools menu. **Open offline replay** returns directly to the selected region's bundled replay. | Retain the exact mode, site, policy, input lineage, decision identity, revision and lease. Historical terminal records keep their original state and are never shown as a new alert on a fresh connection. |

During a region change, the draft lives in the sheet. Keep the admitted map and its original source label. On submission, mark the change pending and withhold current decisions once their source authority is uncertain. Accept a matching terminal command result and a coherent snapshot for the requested session before saving the new preference. Keep tracking a slow command and show progress. On connection loss or refusal, refresh and present the actual admitted session. An accepted region transition updates map extent, traces and Watch together. [Session switching contract](windows-test-release.md#region-selection-and-the-quiet-map)

The card distinguishes **No shaking alert** during verified monitoring, **Waiting for usable shaking data** when measurements fall short of coverage, and **Alert status unavailable** for a lost or unverifiable state. Issue and update include the admitted revision. Cancellation and expiry use explicit terminal text. A disconnect removes the old current decision and its map action. On reconnect use the latest signed admitted state and retain its original clocks. A recovering feed first has to supply usable current evidence for a new evaluation. [Operator parity and acceptance](operator-parity.md#how-to-test-the-milestone)

For a lab profile that allows unqualified host UTC, a usable producer monotonic lease can support the local Watch test. Keep the clock qualification visible. Missing, regressing or unbound lease timing withholds current decisions. Apply any stronger clock checks declared by the live profile. A connection alone supplies no evaluated quiet state.

### Interaction and accessibility

- Use native radio groups for region and mode. Tab follows labels, then secondary and primary commands. Arrow keys stay within a choice group. Escape closes an unsubmitted sheet and restores focus to its opening control. Confirmation dialogs contain focus until closed.
- Anchor progress and footer controls during compact layout changes. At 640 × 420 logical points the setup body can scroll while its main action and the separate Watch state remain reachable. Validate 125% and 200% Windows scaling, High Contrast and Narrator. Announce current state, faults and completion once per change. Use text alongside color in both themes.
- Keep coordinates out of setup diagnostics by default. Show provider, station eligibility, age and clocks in Details when needed. Label the display preview and give it a reversible exit. Local presentation acknowledgement does not change the site policy or decision record.

## Personal testing readiness

Current authored localhost validation covers ordinary station motion, an active saved-site decision, cancellation when the contributing station drops before the lease ends, and recovery of that exact cancellation after a fresh signed local IPC connection. The developer kit can open the two bundled offline station replays. A live feed and a paired native installer still need verification on the actual build testers will receive.

| Boundary | Evidence that enables an experimental personal-testing build |
| --- | --- |
| One applicable live profile | Match one permitted bounded live station feed to exact identities, current StationXML and eligibility. Confirm applicable feed-use and retention scope for the named testers. Exercise current, stale and recovering input on the configured path. Announce host and sample clock quality explicitly. |
| One local observable decision path | Follow supported station or source evidence to the chosen private site and Watch. On the integrated build, check issue, update, station loss, cancellation or expiry, reconnect and fresh eligible input using the exact source and lease. Verify that no evaluation is presented as quiet when evidence or policy is unavailable. |
| Installed runtime | Verify signed setup and the paired binaries on a clean standard-user Windows x64 machine. Check both included offline feeds, runtime startup and isolation, access controls, upgrades, rollback, repair, removal and the compact accessible Watch flow. |

A verified personal-testing build can scope delivery to the in-app Watch card. Qualification for public warning distribution, physical devices and protective action is tracked separately. External warning delivery and automated protective action stay disabled. The experimental installer implements personal live setup once the supported profile and local decision path satisfy the checks above.

### Verify the installed map

Launch the packaged console with the network unavailable. Open both bundled regions and compare a regional and a local camera view at standard and high display scaling. Confirm a coastal harbor, a lake with islands and inland relief retain their geometry while panning and zooming. Switch to the night palette and open the station trace dock on the same recording. The intensity field must retain its original cells. **Map sources** in Watch details or the **Tools** menu identifies the geographic data. Record the exact payload size, renderer adapter and package digest with the installer test. [Atlas sources](../assets/map-context/operator/README.md) · [Capture and filter comparison](reference/ui-capture.md#compare-terrain-filters)

### Implementation handoff

1. Package the existing console and daemon as one verified runtime pair. Implement the native installer states above and check install, repair, previous-version launch and removal as a standard user. Keep the two authored sessions available offline throughout setup and recovery.
2. Extend the existing first-run sheet and Watch Details. Bind the region picker to the local service's session lifecycle. Read the applicable site, policy and feed status through the same projection used by Watch. Use the existing local site registry, startup preferences and display-preview lifecycle. [First-run sheet](../apps/eew-console/src/setup.rs) · [Watch](../apps/eew-console/src/operator.rs) · [Local service](reference/local-service.md)
3. Repeat the exact station-to-Watch loss and recovery control against the installed pair. Exercise a permitted live profile before offering it as ready for personal testing. Capture the app version, provider scope, input and clock classifications, signed decision identities and clean-host readback in the candidate receipt. [Regional development workflow](live-development.md)
