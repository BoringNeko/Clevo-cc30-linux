# clevo-cc-linux

**English** | [简体中文](README.md)

A Linux rewrite of the Clevo (蓝天) Control Center. Based on the DCHU / ACPI
`_DSM` protocol reverse-engineered from the vendor driver, it provides fan and
performance control, keyboard RGB, battery charge thresholds and desktop power integration.
This project is a re-reverse-engineered implementation of
[clevo-v250rnd-linux](https://github.com/BoringNeko/clevo-v250rnd-linux) with a
UI added.

> Verified on COLORFUL P15 23 / CachyOS / Fedora 44.
> For other models, follow [`docs/porting-checklist.md`](docs/porting-checklist.md)
> (with [`docs/hardware-notes.md`](docs/hardware-notes.md) as reference) to verify
> your DSDT read-only first.
> Other Clevo barebones are not guaranteed to work.

## UI Preview

![overview](https://r2.boring520.top/file/clevo/1791721295919_overview.png)

![fan](https://r2.boring520.top/file/clevo/1791721296723_fan.png)

![RGB](https://r2.boring520.top/file/clevo/1791721191886_RGB.png)

![power](https://r2.boring520.top/file/clevo/1791721217689_power.png)

![settings](https://r2.boring520.top/file/clevo/1791721188766_settings.png)

## Features

- **Monitoring**: fan speed (CPU / GPU1), CPU/GPU temperature in Celsius, and the
  fan curve.
- **Control**: fan mode (`auto` / `quiet` / `max` / `maxq` / `customize` — the UI
  label for the firmware's `custom`), a **custom four-point fan curve**
  (command 14, which selects that mode when written; the curve card is only
  shown while it is active, with both lines draggable and save / restore /
  factory-default buttons) and performance mode (`quiet` / `pwrsaving` /
  `performance` / `entertainment` / opt-in `mode4`, labelled `Boost` in the UI
  and `增强` in the tray, requiring a 230 W+ adapter — see [`docs/mode4.md`](docs/mode4.md)),
  through the kernel driver and PolicyKit, fully reversible.
- **Capability discovery**: bypasses unavailable AppSettings EC pages 0..7 using
  GCMD `122/96/16/60/82` for `capabilities` and `profile list`. Performance-mode
  writes validate support first; unrecoverable fields remain unknown.
- **Daemon**: `clevod` is the only long-lived process that touches the hardware.
  It serves `org.clevo.CC` on the system D-Bus, caches readings and persists
  choices.
- **Survives reboots and suspend/resume**: after every successful write,
  `clevod` stores the fan mode, performance mode, custom curve, keyboard
  settings and charge thresholds in `/etc/clevo-cc/clevod.toml`, replays them on
  startup and after resume (`org.freedesktop.login1` `PrepareForSleep`), and
  verifies the EC register via H2RAM (`ec_perf_reg`) 15 seconds later (the EC
  forgets on power loss; the curve is written before `custom` is selected).
  "Restore default" uses the machine's **real factory curve**, snapshotted from
  the EC on a cold boot before anything was written — not a hardcoded table —
  and a warm restart is never mistaken for a cold one.
- **Keyboard RGB**: hardware-selects either per-key ITE `048d:8910` USB HID
  control or the verified single-zone RGB15 ACPI-DCHU path. The local path also
  exposes the standard `clevo::kbd_backlight` LED class device for KDE and
  PowerDevil, with raw brightness `0..191` and an approximately 0.3-second
  software colour fade; `clevod` persists the user configuration.
- **Battery and desktop power**: real battery status and health, authorized
  standard charging thresholds and native FlexiCharger windows with an enable
  switch, firmware value validation, readback and persistence, and kernel
  `platform_profile` integration with the four performance modes. Unsupported
  hardware is reported explicitly. Native read/write, window comparison,
  disable-to-resume charging and reboot replay are verified on the local
  machine; a natural fixed-window charging cycle remains pending on a healthy
  battery. See [`docs/power.md`](docs/power.md).
- **Desktop UI**: a React frontend that runs under either **Tauri 2** (default)
  or **Electron**, talking only over D-Bus; glass dashboard, custom title bar, an
  overview, fan, RGB, power and hotkeys pages, an editable fan curve, light/dark themes,
  custom accent colour/logo/wallpaper, a
  built-in colour picker, display settings (aspect ratio / resolution / zoom, all
  remembered across restarts) and compatibility options. Electron avoids the
  WebKitGTK crashes on the NVIDIA driver — see [`docs/electron.md`](docs/electron.md).
- **System tray**: a native menu that switches the performance mode (`▶` marks
  the active one), opens the control center and quits; closing the window returns
  to the tray and keeps the process running.
- **P15 23 fan telemetry**: on verified firmware and with the updated kernel
  driver, the daemon samples rotation periods every two seconds without the
  full-status command that causes `gpe6E` bursts. The control center updates
  automatically. Without direct period reads, the 60-second rate limit
  remains in place. See [`docs/desktop-ui.md`](docs/desktop-ui.md).
- **Graphics MUX** probes firmware support generically (`PK04` `0x08`/`0x15`)
  to expose read-only status, and enables discrete/hybrid switching on verified
  models such as the COLORFUL P15 23 regardless of BIOS version (other probing
  models can opt in via `clevo_cc.force_mux=1`). PolicyKit authorizes the
  request and the firmware applies it on reboot. [Hardware verification](docs/hardware-notes.md#18-graphics-mux)
- **Login autostart**: a switch in Settings > Application starts the current
  user's UI in the tray at login, with no main window. Both shells support it;
  see [`docs/autostart.md`](docs/autostart.md).
- **Hotkeys, macros & XDG OSD**: the sidebar **Hotkeys** page lets you record
  physical key chords in-UI with live-reloading read-only `evdev` listening
  across both Tauri and Electron shells (defaults mirror Windows Clevo
  `Fn+1/3/Esc/*/+/-` using `Super+Alt`, and keep working while minimised to the
  tray). `clevo-cc hotkey` also offers one-shot `trigger` commands (for
  KDE/GNOME shortcuts, `keyd`, and `kanata`) and standalone `watch`. Writes stay
  authorized through `clevod` and PolicyKit (`cycle-perf` never auto-enters Mode
  4), and XDG `org.freedesktop.Notifications` OSD popups degrade cleanly to logs
  when headless. See [`docs/hotkeys.md`](docs/hotkeys.md).
- **Read-only diagnostics**: `clevo-cc --transport dbus doctor` checks hardware,
  services, permissions and configuration, including a full report on connection
  failures and structured `--json` output. See [`docs/doctor.md`](docs/doctor.md).
- **Safe by default**: writes are off by default; the `acpi_call` transport is
  read-only; unverified firmware constants are clearly marked.
- **Offline-testable**: protocol fixtures, isolated sysfs trees and private
  D-Bus sessions cover reads, writes and rejection paths without hardware.

> Fan control (speed, temperature, curve read/write, fan and performance modes)
> has been verified item by item on real hardware; the record is in
> [`docs/hardware-notes.md`](docs/hardware-notes.md), with the write-path
> details in §7.2 and §10.4.

## Architecture

```
UI (Tauri/Electron + React) ─┐
CLI (--transport dbus)      ─┴─▶ org.clevo.CC (D-Bus, PolicyKit) ─▶ clevod
                                                               ├─▶ kernel driver / acpi_call ─▶ firmware
                                                               └─▶ power_supply / platform_profile
```

- The UI and the `dbus` CLI backend use the daemon. The `driver` and `acpi-call`
  CLI backends also allow direct access and diagnostics; CLI threshold writes
  require D-Bus.
- D-Bus writes require PolicyKit authorization. Threshold writes check readback
  and attempt to restore the previous settings on failure.

## Tech stack

| Part | Technology |
|---|---|
| Protocol / transport / CLI / daemon | Rust (`zbus`, `tokio`, `serde`) |
| Kernel driver | C (ACPI platform driver, GPL-2.0-only, DKMS) |
| Desktop UI | React + TypeScript + Vite + MUI; Tauri 2 or Electron shell |
| Integration | D-Bus, PolicyKit, systemd, udev, DKMS |

## Install

```bash
sudo packaging/install.sh                 # driver (DKMS) + daemon + D-Bus/polkit/systemd/udev/man
sudo packaging/install.sh --enable        # and start clevod now
sudo packaging/install.sh --enable --ui   # start clevod and install the Tauri 2 UI
sudo packaging/install.sh --enable --electron  # ...or the Electron UI (recommended on NVIDIA)
sudo packaging/uninstall.sh               # remove software; does not restore previous charge settings
```

Preview first with `packaging/install.sh --dry-run`. Distribution packages (deb,
rpm, AppImage) are built with `packaging/build-packages.sh` (output in `dist/`);
an Arch/CachyOS `PKGBUILD` is also provided. See
[`docs/install.md`](docs/install.md) for the full guide (options, upgrade,
unprivileged sysfs access, troubleshooting).

## Power Quick Check

```bash
clevo-cc --transport dbus power status --json
# Use only if status advertises native BAT0 control with allowed 40/80 values.
clevo-cc --transport dbus power set-thresholds BAT0 --start 40 --end 80 --enabled true
# Add --apply after reviewing the dry run to set it through PolicyKit.
```

The power page places external power and desktop profiles on the left, with
battery readings and charge controls on the right. Thresholds do not actively
discharge a battery already above the stop percentage. A KDE plugged-in icon
does not prove charging current; see [`docs/power.md`](docs/power.md).

## EC Mode 4 (`Boost` / `增强`) Prerequisites

The optional **`Boost`** performance mode in the UI (labelled **`增强`** in the tray menu and `mode4` / `0x42` in CLI and sysfs) activates the firmware's native EC Mode 4 (`121/25 = 0x42`), bypassing the EC's hardcoded 180 W system power throttle (`_Q6C`) and enabling the stronger EC Boost fan curve. Before using it, make sure the following prerequisites are met (see [clevo-ec-mode4-switcher](https://github.com/BoringNeko/clevo-ec-mode4-switcher) for the full BIOS checklist and reverse-engineering background):

- **230 W+ power adapter**: **do not** run sustained heavy or dual-stress loads in Mode 4 on the stock 180 W adapter, as bypassing the 180 W throttle can overheat or damage an undersized power brick.
- **BIOS hidden power-limit setup (no firmware flashing)**: Mode 4 alone only bypasses the EC `_Q6C` 180 W trap; to unlock the full 140 W GPU and 230 W+ combined envelope, first apply the reversible NVRAM settings from the SREP hidden-menu checklist in [clevo-ec-mode4-switcher](https://github.com/BoringNeko/clevo-ec-mode4-switcher) (GPU `TGP/DB Control` / `Baseline TGP on AC`, CPU/system `Psys PL1/PL2`, and platform `Platform PL1/PL2` / `PSYS PMax Power`).
- **Hardware & cooling**: verified on COLORFUL P15 23 (Clevo `V25xRNx`, BIOS `1.07.09COLO1`); check your DSDT first on other Clevo models and ensure adequate airflow.
- **Safe by default**: desktop `platform_profile = performance` still writes normal performance mode (`2`) and never enters Mode 4 automatically; selecting Performance in the desktop power widget exits Mode 4 back to `2`.

See [`docs/mode4.md`](docs/mode4.md) for protocol details, H2RAM readback (`ec_perf_reg`), and verification commands.

## Documentation

Run `clevo-cc --transport dbus doctor` for read-only hardware, service, permission
and configuration diagnostics. It prints a full report even when the daemon is
unavailable. Add `--json` for structured output or `--config PATH` to match a
custom daemon configuration. Exit status is 1 for failed checks, 0 otherwise;
optional unsupported features are skipped. The default mock backend stays offline.

| Document | Contents |
|---|---|
| [`docs/hardware-notes.md`](docs/hardware-notes.md) | Reverse-engineered protocol facts and verification |
| [`docs/install.md`](docs/install.md) | Install / upgrade / uninstall |
| [`docs/doctor.md`](docs/doctor.md) | Read-only diagnostics, JSON reports and exit status (Chinese) |
| [`docs/power.md`](docs/power.md) | Battery controls, desktop profiles and hardware acceptance (Chinese) |
| [`docs/mode4.md`](docs/mode4.md) | EC Mode 4 (`0x42` / `Boost`) and H2RAM readback (Chinese) |
| [`docs/support-matrix.md`](docs/support-matrix.md) | Support matrix and distribution notes |
| [`docs/porting-checklist.md`](docs/porting-checklist.md) | New-model DSDT porting checklist and report template (Chinese) |
| [`docs/desktop-ui.md`](docs/desktop-ui.md) | Desktop UI pages, settings and tray guide (Chinese) |
| [`docs/autostart.md`](docs/autostart.md) | Tray-only UI login autostart |
| [`docs/hotkeys.md`](docs/hotkeys.md) | Hotkeys, keyd/kanata integration and XDG OSD (Chinese) |
| [`docs/electron.md`](docs/electron.md) | Electron shell: architecture, build, install |

## Notes

Built with Deepseek-V4.1-Flash + GPT + Gemini.

## License

Split licensing: `kernel/` is **GPL-2.0-only**; everything else is
**MIT OR Apache-2.0**. See [`LICENSES/`](LICENSES/).

No vendor code is copied; the reverse-engineering reference under
`ControlCenter-RE/` is read-only.
