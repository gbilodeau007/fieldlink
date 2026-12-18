# FieldLink

IO controller and IDE, written in Rust, for real-time industrial Ethernet devices
(EtherType 0x8892) described by GSDML files.

Version 1 (Windows 11):

- Load GSDML files into a catalog (DAPs, modules, IO data items, parameter records).
- Build a project: devices, names of station, IP addresses, modules per slot, cycle time.
  Modules with selectable subslots (drive telegrams, e.g. SINAMICS "Speed drive" with
  Standard telegram 1) get a picker per subslot; profile APIs such as 0x3A00 are handled.
  PROFIsafe telegrams are listed but not supported.
  Unsaved changes are marked with "*" in the title; New, Open and Quit (menu or window close
  button) ask whether to save them first. Shortcuts: Ctrl+N new, Ctrl+O open, Ctrl+S save,
  Ctrl+Shift+S save as (Cmd on macOS). File > Open recent lists the last 8 projects opened or
  saved (kept in the IDE data folder, next to the GSDML library). Edit > Undo / Redo
  (Ctrl+Z, Ctrl+Y or Ctrl+Shift+Z) step through project edits (devices, modules, settings,
  parameters, trend signals) while offline; typing in a field counts as one step.
- Parameter editor: every visible field of a submodule's parameter records, with drop-downs
  from GSDML value lists, checkboxes for bits, range checks against `AllowedValues`.
  Edits are saved in the project (only records that differ from the GSDML defaults),
  written at connect, or written immediately with "Write to device" while running.
- Trend chart: tick any numeric input or output item (or single bits) to record it in the
  background (10 ms to 1 s sample period, about 200 000 samples per signal). Shared or
  stacked scales, auto or fixed Y range, 5 s to 30 min window, hover cursor with values,
  pause to pan (drag) and zoom (mouse wheel), CSV export. Gaps show while a device is not
  running. The chosen signals and chart settings are saved in the project and recorded
  again when you go online; signals whose device, module or item no longer exists are
  dropped with a note in the log.
- Alarms view: active channel diagnoses (decoded channel, error type, fault / maintenance),
  alarm history with priority, type, slot and details, a red badge on the tab for new
  alarms and a warning sign on devices with an active diagnosis, CSV export of the alarm
  history (all or the selected device; type, slot, module, identifiers, sequence number,
  raw alarm data and decoded details, with local timestamps). The history is kept when you
  go offline and back online (up to 10 000 alarms) and saved with the project in
  `<project>.alarms.json` next to the `.flproj` file; new alarms mark the project as
  unsaved. In Simulation you can make the simulated device send diagnosis and process
  alarms from the same tab.
- Network scan (DCP identify), set name of station and IP, blink LED.
- Connect: DCP name resolution, IP assignment, RPC connect, parameter record writes,
  PrmEnd, ApplicationReady, then cyclic data exchange. Basic alarm acknowledgement.
- IO data view: inputs decoded per data item (type-aware, bits), IOPS/IOCS, frame counters.
- Test values: per data item, per bit (checkboxes) or raw hex, sent every cycle.
- Built-in **Simulation** network with simulated devices, so you can test without hardware.

## Layout

| Crate | Purpose |
|---|---|
| `crates/gsd` | GSDML parser |
| `crates/net` | Raw Ethernet + UDP: Npcap (Windows, loaded at run time), AF_PACKET (Linux / Raspberry Pi), in-memory hub |
| `crates/core` | DCP, RPC, connection blocks, controller engine, simulated device, project model, trend recorder |
| `crates/ide` | `fieldlink` desktop app (egui) |

## Build and run (Windows)

Rust is installed with the GNU toolchain (uses MSYS2 MinGW).
The app icon is drawn in code (`crates/ide/src/icon_art.rs`) and linked into the exe by
`crates/ide/build.rs` with MSYS2's `windres`; without `windres` on the PATH the exe still
builds, without an icon (cargo prints a warning). The same resource holds the version info
(Properties > Details: description, product name, version from Cargo.toml). The release exe is
`target/release/fieldlink.exe` and needs only Windows' own DLLs.

```powershell
cargo run --release -p fieldlink-ide
```

```powershell
cargo test
```

### Installer

`installer\build-installer.ps1` builds the release exe and then the installer
`dist\FieldLink-Setup-<version>.exe` with Inno Setup 6 (`winget install JRSoftware.InnoSetup`).
The setup installs for the current user without admin rights (or for all users, chosen at
the start), adds a Start menu shortcut (desktop shortcut optional) and an entry in
Settings > Apps with an uninstaller, and (option, on by default) opens `.flproj` files with
the IDE on double-click; the IDE also opens a project given on its command line
(`fieldlink.exe plant.flproj`). If FieldLink is already running, the project opens in that
window (asking to save changes first) and it comes to the front, instead of a second copy
starting. Uninstalling removes the association and keeps projects
and `%APPDATA%\FieldLink`.
Silent install: `FieldLink-Setup-<version>.exe /VERYSILENT /CURRENTUSER`.

```powershell
.\installer\build-installer.ps1
```

#### Code signing

To sign `fieldlink.exe`, the setup program and its uninstaller, install a code-signing
certificate in the Windows certificate store (Current User > Personal, or a hardware token)
and pass its thumbprint:

```powershell
.\installer\build-installer.ps1 -CertThumbprint <thumbprint>
```

or set `FIELDLINK_SIGN_CERT` to the thumbprint. Signing uses PowerShell's
`Set-AuthenticodeSignature` (no Windows SDK needed) with SHA-256 and by default a timestamp from
`http://timestamp.digicert.com` (change with `-TimestampServer` or `FIELDLINK_TIMESTAMP_URL`;
only the file hash is sent). Without a thumbprint the installer is built unsigned. Find
thumbprints with `Get-ChildItem Cert:\CurrentUser\My -CodeSigningCert`.

#### Azure Artifact Signing (formerly Trusted Signing)

Instead of a certificate you can sign with Microsoft's cloud service:

1. In Azure: an Artifact Signing account with a certificate profile, and the
   **Artifact Signing Certificate Profile Signer** role for the account that signs.
2. On the build PC: `winget install -e --id Microsoft.Azure.ArtifactSigningClientTools`
   (SignTool, the signing dlib and .NET 8), and an Azure login: `az login`, or
   `AZURE_TENANT_ID`, `AZURE_CLIENT_ID` and `AZURE_CLIENT_SECRET` for a service principal.
3. Copy `installer\artifact-signing.sample.json`, fill in the account endpoint (for the
   account's region, e.g. `https://eus.codesigning.azure.net`), account name and
   certificate profile name, then:

```powershell
.\installer\build-installer.ps1 -ArtifactSigningMetadata C:\path\to\artifact-signing.json
```

or set `FIELDLINK_ARTIFACT_SIGNING_METADATA`. Signatures are timestamped by
`http://timestamp.acs.microsoft.com` (required: the service's certificates last 3 days).
If SignTool or the dlib are not found, set `FIELDLINK_SIGNTOOL` / `FIELDLINK_DLIB`.

#### GitHub Actions

`.github/workflows/installer.yml` runs the tests and builds the Windows installer and the
Linux packages for every push to `main` and every pull request, and uploads them as run
artifacts ("FieldLink-Setup", "FieldLink-Linux-amd64", "FieldLink-Linux-arm64"). Linux is
built for x86-64 and, natively on GitHub's Arm runner, for arm64 (Raspberry Pi); both
also run the raw Ethernet test as root, install the .deb and check that the app starts.
Pushing a tag
`v<version>` that matches the version in `Cargo.toml` (e.g. `git tag v0.1.0 && git push
origin v0.1.0`) also publishes a GitHub release with all packages attached. Windows
signing is optional and skipped for pull requests:

- Artifact Signing: repository variables `ARTIFACT_SIGNING_ENDPOINT`,
  `ARTIFACT_SIGNING_ACCOUNT`, `ARTIFACT_SIGNING_PROFILE`, plus secrets `AZURE_CLIENT_ID`,
  `AZURE_TENANT_ID`, `AZURE_SUBSCRIPTION_ID` of an app registration with a federated
  credential for the repository (OIDC, no stored key) and the signer role.
- Certificate: secrets `SIGNING_PFX_BASE64` (the .pfx, base64) and `SIGNING_PFX_PASSWORD`.

### Real hardware on Windows

1. Install **Npcap** from https://npcap.com (default options are fine). Without it only
   the Simulation network is available.
2. Give the PC's Ethernet adapter a static IPv4 address in the devices' subnet
   (e.g. 192.168.0.1/24).
3. Allow the app through Windows Firewall (UDP port 34964). Devices send
   "application ready" to that port; if it is blocked the connect stops at
   "waiting for application ready".
4. In the IDE: pick the adapter in the toolbar ▸ Go online ▸ Network tab ▸ Scan ▸
   "Assign selected" (sets name + IP from the selected project device) ▸ IO data ▸ Connect.

Use a cycle time of 8 ms or more on Windows; a desktop OS cannot keep 1 ms cycles reliably.

## Linux

Packages are attached to each GitHub release (built on Ubuntu 22.04; needs glibc 2.35 or
newer: Ubuntu 22.04+, Debian 12+, Fedora 36+ and similar).

- **Debian / Ubuntu**: `sudo apt install ./fieldlink_<version>_amd64.deb`. Installs
  `/usr/bin/fieldlink`, the menu entry, icons and the `.flproj` file type, and grants
  the binary the `CAP_NET_RAW` capability so it can use raw Ethernet without root.
  Remove with `sudo apt remove fieldlink`.
- **Other distributions**: unpack `fieldlink-<version>-linux-x86_64.tar.gz` and run
  `./install.sh` (to `~/.local`) or `./install.sh --system` (to `/usr/local`). It asks for
  `sudo` to set the capability.

Raw Ethernet needs `CAP_NET_RAW`. If the capability is missing (e.g. a binary you built
yourself), going online on a real adapter says so; grant it with
`sudo setcap cap_net_raw+ep /path/to/fieldlink`. The simulation works without it.
Rebuilding or copying the binary drops the capability. Any user who can start the binary
can capture and send raw frames on the PC's interfaces, as with Wireshark's capture
helper.

Real hardware: give the Ethernet interface a static address in the devices' subnet and
allow UDP port 34964 in the firewall if one is active (e.g. `sudo ufw allow 34964/udp`).
The window needs Vulkan or OpenGL (Mesa is fine); file dialogs use the desktop portal
(`xdg-desktop-portal` with a backend such as `xdg-desktop-portal-gtk`).

### Raspberry Pi

Use the `arm64` packages (`fieldlink_<version>_arm64.deb`, or
`fieldlink-<version>-linux-aarch64.tar.gz`) on a **Raspberry Pi 4, 400, 5, CM4 or CM5**
with **64-bit Raspberry Pi OS** (Bookworm or newer) and the desktop:

```sh
sudo apt install ./fieldlink_<version>_arm64.deb
```

Then start FieldLink from the menu (Programming or Other) or with `fieldlink`.

- Connect the devices to the Pi's wired port (`eth0`), not Wi-Fi, and give `eth0` a
  static address in the devices' subnet. On Bookworm (NetworkManager), for example:
  `sudo nmcli con mod "Wired connection 1" ipv4.method manual ipv4.addresses 192.168.0.1/24`
  then `sudo nmcli con up "Wired connection 1"`.
- Use a cycle time of 8 ms or more, as on a PC.
- 32-bit Raspberry Pi OS and older boards (Pi 3 and earlier, Pi Zero) are not supported:
  the window needs the OpenGL ES 3 / Vulkan driver of the Pi 4 and newer.

### Build on Linux

```sh
sudo apt install build-essential libxkbcommon-dev libwayland-dev libx11-dev
cargo build --release -p fieldlink-ide      # target/release/fieldlink
./installer/build-linux.sh                  # dist/*.deb and dist/*.tar.gz
```

## Quick test without hardware

1. Catalog ▸ expand "FieldLink Example" ▸ click "FieldLink Sim DAP" ▸ Add device.
2. Click modules in the catalog to plug them into free slots.
3. Network: "Simulation" ▸ Go online ▸ IO data ▸ Connect.
4. Type output test values and press Send. The simulated device loops output bytes back
   into its inputs, so you see them arrive on the input side.

## Roadmap

- **v2 Linux PC**: packaged (.deb, tarball) and tested in CI; not yet tested with real
  devices on Linux.
- **v3 Raspberry Pi**: arm64 packages for 64-bit Raspberry Pi OS, built and tested in CI
  on an Arm runner; not yet tested on a Pi with real devices.
- Extended IDE integration (RhubarbPI IDE) after the base IDE is tested.

## Known limits of v1

- One AR per device, RT class 1 (unsynchronized), no RPC fragmentation
  (very large configurations are rejected).
- Interface/port (PDev) parameter records are not written.
- Changing a slot's module discards that slot's parameter edits.
- Alarm items other than channel diagnosis (e.g. maintenance, upload/retrieval) are shown
  as raw hex in the alarm history.
- Tested end to end against the built-in simulator only; not yet against real devices.
