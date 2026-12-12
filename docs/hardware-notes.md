# Hardware notes — ACPI verification (S5)

Machine: **COLORFUL P15 23** (DMI `sys_vendor=COLORFUL`, `product_name=P15 23`,
`board_name=P15 23`), CachyOS, kernel-provided ACPI tables.

Method: read-only `acpidump -b` + `iasl -d`, then manual inspection of
`dsdt.dsl`. No `acpi_call`, no writes. Raw artifacts live in `acpi-verify/`
(git-ignored; regenerate with `scripts/verify-acpi.sh`).

## 1. Device confirmed present

`dsdt.dsl:101997` defines the DCHU device:

```asl
Device (DCHU)
{
    Name (_HID, "CLV0001")
    Name (_UID, One)
    Method (_DSM, 4, Serialized) { ... }
}
```

`CLV0002` also exists (`dsdt.dsl:107501`).

## 2. `_DSM` GUID confirmed

`dsdt.dsl:102043`:

```asl
If ((Arg0 == ToUUID ("93f224e4-fbdc-4bbf-add6-db71bdc0afad")))
```

This is exactly `ACPIBIOS_READ` from the reference. The two other GUIDs appear
as raw buffers in the same method:

| Bytes at `_DSM` | GUID | Use in DSDT |
|---|---|---|
| `34 79 6D 0B B5 1E 3E 45 58 25 D9 45 07 2A 45 AA` | `{0B6D7934-…}` (WRITE) | acquires EC mutex, returns `0x80000002` (stub) |
| `27 EF 76 60 0E 16 86 46 35 E5 92 4A 50 B4 DE AA` | `{6076EF27-…}` (EVENT) | returns `0x80000002` (stub) |

## 3. `_DSM` signature and argument layout (verified)

```asl
Method (_DSM, 4, Serialized)
{
    If ((Arg0 == ToUUID ("93f224e4-...")))
    {
        Local1 = Acquire (EC.PATM, 0x64);
        If ((Local1 == Zero)) {
            Switch (Arg2) { ... }
        }
    }
}
```

- `Arg0` = UUID (Buffer 16).
- `Arg1` = Revision (passed through to helpers).
- `Arg2` = **FunctionIndex = command number** (dispatch key).
- `Arg3` = **Package**; element `[0]` is the 256-byte payload Buffer.
  Confirmed by `BUFF = DerefOf (Arg2 [Zero])` inside `PK0E`/`PK04`.
- Return value is the 256-byte `BUFF` (a Buffer), or an integer status.

> **Design correction**: the Windows bridge sent a raw 256-byte buffer; the ACPI
> method expects a *Package containing that buffer* as `Arg3`. The `acpi_call`
> transport must pass `Arg3` as `{ buffer }`.

## 4. Command dispatch map (verified)

`_DSM` `Arg2` → helper (nested inside `Device(DCHU)`):

| Command (dec) | Command (hex) | Helper | Meaning |
|---|---|---|---|
| 4 | `0x04` | `PK04` | EC/GPU/panel misc (per sub-command `BUFF[0]`) |
| 7 | `0x07` | `PK07` | battery package |
| **12** | `0x0C` | `PK0C` | **fan status** |
| **13** | `0x0D` | `PK0D` | **fan curve read** |
| **14** | `0x0E` | `PK0E` | **fan curve write** |
| 17 | `0x11` | `PK11` | OEM/custom id |
| 1,5,6,8,9,10,16,18,50,51,52,56,57,59,60,61,62,63,65,66,67,69,70,71,73,75,77,78,79,80,81,82,83,84,86,87,88,89,90,91,92,93,94,95,96,97,98,99,100,101,102,103,104,105,114,115,116,117,118,119,120,121,122,123,125,126,127 | | `GCMD` | general command family |
| 19,20,29,31,32,33,34,35,38,39,42,44,46,47,48,49,50,52,55,86,87,88,90,91,94,95,99,100,101,102,103,104,107,108,109,110,115,118,120,121,122,123,124,125,126,127 | | `SCMD` | secondary command family |

The fan commands and command `121`/`0x79` are all reachable.

## 5. Command 12 — fan status (`PK0C`), verified offsets

Built as a 0x100 buffer; EC fields copied in:

| Buffer offset | Word/Byte | EC field | Meaning |
|---|---|---|---|
| `0x00` | W000 | — | zero |
| `0x02` | W001 | `RPM1` | CPU fan RPM |
| `0x04` | W002 | `RPM2` | GPU1 fan RPM |
| `0x06` | W003 | `RPM3` | GPU2 fan RPM |
| `0x08` | W004 | `BPV0` | (battery/board value) |
| `0x0A` | W005 | EC `0xB1 0x19` block | dword |
| `0x0E` | W006 | `BPR0` | (board) |
| `0x10` | W007 | EC `0xC0 0x03` byte | CPU temp |
| `0x11` | W008 | EC `0xC0 0x02` byte | GPU1 temp |
| `0x12` | W009 | EC `0xC0 0x02` byte | (same source) |
| `0x13` | W010 | EC `0xC0 0x00` byte | GPU2 temp |
| `0x14` | W011 | EC `0xC0 0x00` byte | GPU2 temp |
| `0x15` | W012 | EC `0xC0 0x00` byte | GPU2 temp |
| `0x16` | W013 | EC `0xC0 0x01` byte | (fan/thermal) |
| `0x17` | W014 | EC `0xC0 0x01` byte | (fan/thermal) |
| `0x18` | W015 | EC `0xC0 0x01` byte | (fan/thermal) |

`RPM1/2/3` are 16-bit ACPI fields in the `RAM` SystemMemory region, not in
the `EC81` EmbeddedControl region. AML copies their integer values into native
`WordField`s. The period itself is decoded as **big-endian** from the reply;
byte-swap the integer when reading the ACPI field directly.

On BIOS `1.07.04COLO2`, a read-only test of these three fields returned the same
raw periods as three paired command-12 reads. CPU fan speeds were 1985–1991 RPM;
both GPU periods were zero throughout the test. Direct reads (including five
reads two seconds apart) added no `gpe6E` interrupts in that test, whereas
command 12 added 111–114 interrupts per read. This comparison does not cover a
spinning GPU fan or other firmware versions.

On 2026-11-25, an end-to-end check on the same P15 23 firmware used the v0.2.3
driver and `clevod` with two-second RPM-only polling and `gpe6E` unmasked:

| 60-second run | `gpe6E` increase | Peak one-second increase |
|---|---:|---:|
| Low load | 0 | 0 |
| Light web load, GPU fan spinning | 12 | 2 |

The Control Center displayed approximately 2,000–3,000 RPM for the GPU fan
without manual refresh. Neither run reproduced the recurring interrupt bursts
from full-status polling. This validates the GPU fan display under light load,
not a paired RPM comparison against command 12 while that fan was spinning.

## 6. Command 13 — fan curve read (`PK0D`), verified offsets

| Buffer offset | EC field |
|---|---|
| `0x0B` | `KBBH` (keyboard backlight brightness?) |
| `0x0C` | `FANQ` |
| `0x0F` | `KBTP` (keyboard type) |
| `0x10` | `F1T1` |
| `0x11` | `F1D1` |
| `0x12` | `F1T2` |
| `0x13` | `F1D2` |
| `0x14` | `F1T3` |
| `0x15` | `F1D3` |
| `0x16` | `F1T4` |
| `0x17` | `F1D4` |
| `0x18..0x1F` | `F2T1..F2D4` |
| `0x20..0x27` | `F3T1..F3D4` |
| `0x2B` | `KPCR` |

**Important**: this machine has **four real curve points** (T1..T4, D1..D4), not
three plus a synthetic `(100,100)`. The reference's "fixed 4th point" is actually
a real EC field here. `F1/F2/F3` are CPU / GPU1 / GPU2.

## 7. Command 14 — fan curve write (`PK0E`), verified offsets

Receives `BUFF = DerefOf(Arg2[0])` and writes:

| Incoming offset | EC field |
|---|---|
| `0x02` | `F1T2` |
| `0x03` | `F1D2` |
| `0x04` | `F1T3` |
| `0x05` | `F1D3` |
| `0x06..0x09` | `F2T2/F2D2/F2T3/F2D3` |
| `0x0A..0x0D` | `F3T2/F3D2/F3T3/F3D3` |
| `0x0E..0x1D` (words) | `F1R1/F1R2/F1R3`, `F2R1/F2R2/F2R3`, `F3R1/F3R2/F3R3` |

Returns `0x14` (20). T1/D1 and T4/D4 are not sent in the write payload.

### 7.2 Four behaviours that only showed up on hardware

The layout above was known from the DSDT from the start; what took four attempts
to get right were the *semantics* around it. All four are now implemented and
stress-tested (10 rounds, 40 read-back checks, `scripts/curve-test.sh`).

**a) The success code is `0x14`, not the command number.**

`SCMD`/`GCMD` (e.g. `121`) answer with the command number itself, so the first
driver revision treated "returned != function" as failure. Command `14` answers
`20`, exactly as recorded above — so a *successful* write was reported as
`-EIO`. Each command family needs its own success mapping (see
`clevo_proto::is_success_status`).

**b) Command 14 replaces the whole table.**

Sending a payload whose other channels are zero **wipes those channels**. The
driver therefore does a **read-modify-write**: it fetches the current curve
(command 13), merges only the named channels, and sends the whole thing back.
A caller changing one fan does not have to resend the others.

**c) The read and write payloads do not share a layout.**

This is the trap that cost the most time:

| | command 13 (read) | command 14 (write) |
|---|---|---|
| `[2..3]` | CPU **fan period** | `F1T2`/`F1D2` |
| `[6..7]` | GPU2 **fan period** | `F2T2`/`F2D2` |
| curve data | `[0x10..0x27]` | `[2..0x0D]` |

Copying the command-13 reply straight into a command-14 payload therefore feeds
**fan rotation periods in as curve points**. The merge must decode by offset and
re-emit in the write layout; a raw buffer copy is wrong even though the two look
similar.

**d) A channel that cannot be encoded is skipped only if it is unchanged.**

Validation exists to stop a user writing a broken curve, but it must not make a
broken table unrepairable: a restore necessarily echoes back whatever the EC
holds. The rule implemented is: a named channel whose values differ from the
EC's own and cannot be encoded is rejected (`-EINVAL`); one that is identical to
what the EC already has is skipped, so a corrupt table can still be overwritten
with good values.

### 7.3 Writing from a shell

`fan_curve_store` handles one *write()* at a time, and a multi-line
`printf ... > fan_curve` is split by the shell into several writes — each
performing its own read-modify-write. That is functionally fine (every pass
starts from the EC's latest state) but means the shell's exit status reflects
only the last line. Write one channel per call and check the read-back:

```bash
echo "cpu: 0,0 50,100 70,170 0,0" | sudo tee /sys/devices/platform/CLV0001:00/fan_curve
```

### 7.4 What the write actually does, confirmed on hardware

§7.2 covers semantics discovered while writing the driver. This section records
what a full write/read cycle proves about the *firmware's* behaviour, verified
by writing a chosen curve and reading the EC back.

**Only the middle two points are stored.** Write `cpu: … 55,102 75,179 …` and
the EC keeps its own T1/T4:

```text
before:  cpu: 40,63 60,91 80,135 100,255
write:   cpu: 40,20 55,40 75,70 95,100      (duty as percentages)
after:   cpu: 40,63 55,102 75,179 100,255
              ↑ EC's      ↑ ours      ↑ EC's
```

T1/D1 and T4/D4 are unchanged, which matches the payload layout: command 14
never carries them.

**Slopes follow the same rule.** Only R2 — the slope of the segment the write
fully specifies — is meaningful. R1 and R3 are derived from T1/T4, which are not
sent, so a caller must leave them alone and let the EC keep what it has. The
kernel driver's encoder writes only R2, and the userspace encoder was aligned
with it; sending our own R1/R3 would have overwritten the EC's with a slope
computed from points it never received.

**The percentage round-trips.** Duty is given as `0..100` and stored as the
EC's raw `0..255`; `40% → 102`, `70% → 179`, `100% → 255`, and reading back
converts the other way with at most one unit of rounding error. Note this
conversion lives in `clevo-proto` only. It is *not* applied at the D-Bus
boundary or in the UI: `GetCurve` already emits percentages
(`[[40,25],[55,40],[75,70],[100,100]]`), while `cat fan_curve` shows raw bytes
(`40,63 55,102 75,179 100,255`). Converting again at either of those layers
turns 100% into 255 and the daemon rejects it as out of range.

**A channel the write does not carry is not validated.** Command 14 only
concerns the middle pair. A two-fan machine can still hold leftovers in GPU2 —
the live EC reports `gpu2: 0,0 50,100 70,170 0,0`, so T1 and T4 are zero while
T2/T3 are not — and demanding that all four points increase made a curve just
read from the EC impossible to send back. Validation and encoding now both key
on the middle points, the same rule the driver and the kernel use:
`T2 == 0 && T3 == 0` means "leave this channel alone".

## 8. Command 121 (`0x79`) — sub-commands (verified)

In `GCMD`/`SCMD`, `Arg1` is the command and `ARGS = Arg2` (an Integer here):
`sub = (ARGS >> 24) & 0xFF`, `value = ARGS & 0xFFFFFF`. This matches the
protocol's `payload[3] = sub` little-endian encoding.

| Sub | Handler | Meaning |
|---|---|---|
| `0x01` | `ECMD 0x02 0x00 0xD7 <mask>` | fan mode: value 0→`0x02`, 1→`0x10`, 2→`0x08`, 5→`0x01`, 6→`0x04`, 7→`0x20`, 8→`0x40` (bitmask on EC) |
| `0x05` | `ECKS` bit4 | |
| `0x07` | | |
| `0x19` (25) | `CPCM`, `APPM[value]`, EC `0x03 0x00 0xD8 0x01` | **performance mode**: low 6 bits `Local2 = value & 0x3F` must be `< 0x04` and `PSF4 & 0x04` set (`APPM = {2,3,1,0}`, `ECPM = {3,2,0,1,2}`); **bit 6 (`0x40`)** bypasses `APPM` and sends `0x04` (EC Mode 4 / Boost, e.g. `0x42` = 66); **bit 7 (`0x80`)** sets DTT manual flag `DTTF` (keep `0` on Linux) |
| `0x1A` (26) | | |

The reference says fan mode `0`=auto, `8`=quiet; the DSDT shows the mapping is a
bitmask, **not** a direct enum. `SetWMI(121,1,mode)` writes one bit per mode;
`0` clears all bits (auto). This needs care in the implementation.

## 9. Capability gate

- `_STA` returns `0x0F` only if `(PSF0 & 0x80) != 0` and `OSYS >= 0x07DC`.
- Performance mode sub `0x19` requires `PSF4 & 0x04`.
- **AppSettings (`IOCTL 0x32240C`, `page 0..7`) is not a firmware/EC channel**:
  Ghidra decompilation of `AcpiBridge.sys` (`FUN_140006a4c` at `0x140006a4c`)
  confirms that `0x32240C` opens the driver's Windows Parameters registry key
  (`0x20019` `KEY_READ` / `0x20006` `KEY_WRITE`) and reads/writes a 4096-byte
  (`0x1000`) `REG_BINARY` value named `AppSettings` cached in driver memory —
  it never calls ACPI or touches the EC. On Linux, `/etc/clevo-cc/clevod.toml`
  provides the persistence store and GCMD `122/96/16/60/82` provides direct
  hardware capability discovery without fabricating a synthetic AppSettings
  page.

### 9.1 GCMD capability fallback

The kernel driver exposes a read-only `capabilities` attribute containing one
`<decimal command>=0x<32-bit value>` line for each query. It calls DCHU `_DSM`
with `Package { Buffer(256) }` and treats the integer return as data, not a
write success status. The `acpi_call` backend cannot construct that package,
so it uses the parallel `\\_SB.WMI.GCMD(0, command, 0)` scalar entry point
present in the same DSDT. Only these five read queries are allowed.

| Query | Value | Use |
|---|---|---|
| 122 (`0x7a`) | PSF2 | bit 20: MSHybrid switching; bit 23: CPU OC |
| 96 (`0x60`) | PSF4 | bit 2: performance-mode command gate; bits 12/13: DTT/AMD manual |
| 16 (`0x10`) | filtered PSF5 | bit 0: power-mode application; bit 1: Flexikey |
| 60 (`0x3c`) | GPU power state | retained as state, not converted into capability flags |
| 82 (`0x52`) | PSF1 | retained raw; bits 4..5 are a default mode, not page 7's UI id |

On this verified ABI, command `121/25` accepts all four plain modes `0..3`
when PSF4 bit 2 is set. Discovery also requires command 16 bit 0, the vendor's
power-mode application flag. GCMD cannot recover page 7's individual mode
mask, UI id, TurboFan, NVIDIA PowerOff, or slow-fan flags. Those unrecoverable
fields stay `None` (`unknown` in the CLI, `null` in JSON).

`GetCapabilities` on `org.clevo.CC` returns typed JSON, including its source
and all five raw values. Both `capabilities` and `profile list` work through
the driver, `acpi_call`, mock, and D-Bus backends. Real page 7 fixtures remain
authoritative. Missing queries, malformed responses, `0x80000002`, and
all-ones error returns fail discovery. `set_perf_mode` requires successful
discovery and a supported mode before sending a write or persisting a choice;
it no longer silently ignores capability-read errors.

On 2026-10-11, the updated module returned the following live values:

```text
122=0x70020053
96=0x0000021c
16=0x00000893
60=0x00000000
82=0x04680025
```

Direct sysfs, driver CLI and D-Bus returned matching values; `profile list`
advertised all four modes. A D-Bus dry run and an applied performance-mode 2
write both succeeded. Unsupported-mode rejection is covered by offline tests;
the local firmware advertises all four modes. Older loaded modules without
`capabilities` must be upgraded/reloaded, along with the daemon providing
`GetCapabilities`.

## 10. LIVE READ VERIFICATION (acpi_call, read-only) — SUCCESS

`acpi_call` works for reads. The decisive correction: the `_DSM` Arg0 UUID bytes
are **not** what the reference doc's prose suggested. Extracted directly from the
raw AML (`dsdt.dat` at offset ~506998):

```
e4 24 f2 93 dc fb bf 4b ad d6 db 71 bd c0 af ad
```

This is exactly the 16-byte header found in the original `InsydeDCHU.dll`
(reference README §4.3), confirming the mapping. (An earlier attempt used
`e4 f2 24 93 …`, which was wrong.)

Working call:

```
\_SB.DCHU._DSM b e424f293dcfbbf4badd6db71bdc0afad 0 12 b00
```

`_STA` → `0xf`, both cmd 12 and cmd 13 return buffers. **`Arg3` as a bare
Buffer is accepted on the read path** (the `DerefOf(Arg2[0])` only executes on
the write path, command 14). Command 2 returns `AE_AML_BUFFER_LIMIT` (needs a
larger buffer), which is expected.

### 10.1 Command 13 (fan curve) — live sample

```
FANQ [0x0c] = 2                 -> fan_count = 2 (CPU + GPU1; GPU2 absent)
KBTP [0x0f] = 6                 -> keyboard type 6
F1 CPU : (40,63) (60,91) (80,135) (100,255)   [T,D] D is raw 0..255
F2 GPU1: (40,63) (60,91) (80,135) ( 99,255)
F3 GPU2: all zero
```

Confirmed: **four real curve points** T1..T4/D1..D4, D normalised 0..255, and
`fan_count` is authoritative (2 on this machine). The reference doc's synthetic
`(100,100)` 4th point is wrong for this firmware.

### 10.2 Command 12 (fan status) — live sample under load (CONFIRMED endianness)

Sampled 5 times with two `yes` processes running. Reply is a stable **42-byte**
buffer. Key values:

| Sample | `[2..3]` BE | `[4..5]` BE | `[6..7]` |
|---|---|---|---|
| 1 | 462 | 473 | 0 |
| 4 | 452 | 464 | 0 |
| 5 | 452 | 464 | 0 |

- **RPM is big-endian**: `rpm = (b[2] << 8) | b[3]`. Interpreted little-endian
  the values would be ~50000 rpm, which is physically impossible; big-endian
  gives ~450–470 rpm, which changes with load. This matches the reference docs.
- `[6..7] = 0` on every sample → only two fans, consistent with command 13's
  `fan_count = 2`.
- The reply is **42 bytes**, not the 0x100 the DSDT builds.

The duty/temperature layout was left unverified in an earlier revision because
the 42-byte reply did not match `PK0C`'s declared field list. It has since been
resolved — see §10.4.

### 10.3 Command 12 reports a rotation PERIOD, not rpm (resolved)

The original Control Center UI (`Page_system_monitor.cs::UpdateUI_CPUFan`)
converts the raw value before display:

```csharp
num = 60.0 / (5.565217391304348E-05 * num) * 2.0;   // = 2_156_250 / raw
```

So the EC stores the fan rotation **period**; rpm = 2 156 250 / raw. A raw 452
therefore means ~4770 rpm, matching what Windows Control Center shows ("a few
thousand"). Raw 0 (fan stopped) is displayed as 0.

Implemented as `clevo_proto::fan_status::period_raw_to_rpm`.

Temperature is also converted in the CC source (`RWReg.cs::CalCPUTemp`) using a
TDP-class-dependent piecewise formula; the TDP class is looked up from
`cpu.ini` by CPU model. **This is now reproduced**: see §10.4 for the verified
offset (`[18]`) and the five TDP classes. The GPU temperatures need no
conversion.

The conversion is implemented but **off by default**: this machine's CPU has no
`cpu.ini` entry, so the raw byte is already Celsius and a curve would make the
reading 15-30 °C worse. §10.4 records all three wrong answers this took, so they
are not repeated.

## 11. Resolved and still-open items

Resolved since the original list:

- [x] RPM endianness — big-endian, and it is a rotation period (`2156250/raw`).
- [x] Fan-mode value semantics — `121/1` buttons (auto/max/silent/maxq/custom/quiet).
- [x] `_DSM` Arg3 shape — Package{Buffer} for reads, Package{Integer} for 121.
- [x] Command 12/13 live reads and command 121 writes.
- [x] **Command 12 temperature offsets** — §10.4. CPU at `[18]` (raw), GPU at
      `[21]`/`[24]` (Celsius). There are no duty fields in this reply; an
      earlier revision invented a `[16..18]` duty triple that does not exist.
- [x] **`CalCPUTemp` temperature conversion** — implemented with all five
      vendor classes, but the *default is no conversion*: this machine's CPU is
      not in the vendor `cpu.ini`, so the raw byte is already Celsius (§10.4).
      Two earlier revisions got this wrong in opposite directions.
- [x] **Custom curve write (command 14)** — byte layout in §7, implemented in
      `clevo_proto::fan_curve::encode_curve`, the kernel driver and `clevod`.
      Slope formula corrected; see §7.1. A slope-equivalence test pins it.
- [x] **What the write stores** — only the middle two points; T1/T4 and the
      slopes R1/R3 stay the EC's (§7.4). Confirmed by write-then-read-back.
- [x] **Duty units across the layers** — percent in `clevo-proto` and on
      D-Bus, raw `0..255` only at the EC and in sysfs. Converting anywhere else
      breaks the round trip (§7.4).
- [x] **Partly populated channels are writable** — a leftover GPU2 with
      `T1 = T4 = 0` is valid; validation and encoding key on the middle points,
      matching the driver and the kernel (§7.4).
- [x] **The `fan_curve` text protocol** — the read side emits
      `fan_count=` / `kb_type=` lines, the write side requires a `:` in every
      line; the mismatch made every daemon-driven write fail (§13.4).

Still open:

- [x] `121/25` value semantics beyond `< 4` (`APPM = {2,3,1,0}`, `ECPM = {3,2,0,1,2}`) —
      resolved against DSDT and verified on live hardware (§8, §19).
- [x] The AppSettings channel (`0x32240C`) — resolved from `AcpiBridge.sys`
      (`FUN_140006a4c`): it is strictly a 4096-byte Windows Registry
      `REG_BINARY` value (`L"AppSettings"`), not an ACPI/EC interface. Linux
      persistence lives in `/etc/clevo-cc/clevod.toml` and hardware capability
      probing uses GCMD `122/96/16/60/82` (§9).
- [x] TurboFan / EC Mode 4 (`121/25` bit 6 = `0x40`, value `0x42` = 66) and DTT
      (bit 7 = `0x80`, kept `0` on Linux) — verified on `1.07.09COLO1` and
      exposed as explicit opt-in `mode4` (§19, `docs/mode4.md`).
- [x] **Custom curve write (command 14) — verified on hardware.** 10 rounds of
      write/read-back via `scripts/curve-test.sh`, 40 checks, all passing; no
      kernel BUG/Oops/usercopy. See §7.2 for the three behaviours that only
      surfaced on the machine (success code `0x14`, whole-table replace, and the
      read/write payload layout mismatch).

## 10.4 Command 12 duty and temperature offsets — resolved on hardware

This took three attempts. The layout below is from the vendor's own code
(`RWReg.cs::UpdateWMI12`) and was then **confirmed against live bytes**, which
is what the two earlier attempts lacked.

### The vendor's field map

```csharp
cpu_temp  = CalCPUTemp(GetTDP(), array[18]);  // raw, TDP-class dependent
gpu1_temp = array[21];                        // already Celsius
gpu2_temp = array[24];                        // already Celsius
```

So on the wire:

| Offset | Content |
|---|---|
| `[2..3]` | CPU fan period, big-endian |
| `[4..5]` | GPU1 fan period, big-endian |
| `[6..7]` | GPU2 fan period (always 0 here) |
| `[18]` | CPU temperature, raw (see below) |
| `[21]` | GPU1 temperature, direct Celsius |
| `[24]` | GPU2 temperature, direct Celsius |

There are **no duty-cycle fields** in this reply.

### What `CalCPUTemp` actually does on this machine: nothing

`CalCPUTemp` selects a piecewise curve by TDP class, and `GetTDP` looks that
class up from `cpu.ini` **by CPU model string**. When nothing matches, `TDP`
stays empty and the `switch` falls through to `default => set_remote`: the raw
byte is returned **unchanged**.

Measured on the P15 23, the unmatched case is the one that applies:

| | `[18]` raw | `sensors` Package |
|---|---|---|
| idle | 52 | 54 °C |
| load | 88 | 87 °C |

The raw byte is Celsius within 1-2 °C. Forcing the 47 W curve turns 54 into 39
and 87 into 57 - an error of 15-30 °C in the *wrong* direction. **The correct
default is therefore no conversion**, and a TDP class should only be set when
the CPU genuinely matches one of the vendor's `cpu.ini` sections.

### Live confirmation (idle vs. 4x `yes` for 20 s)

| | `[2..3]` BE | `[4..5]` BE | `[18]` | `[21]` |
|---|---|---|---|---|
| idle | 0 | 0 | 37-52 | 33-35 |
| load | 639 | 683 | 87-88 | 35-36 |

- **Fan periods check out exactly.** At load the kernel driver's hwmon reported
  `fan1_input = 3374`, `fan2_input = 3157`; `2156250 / 639 = 3374` and
  `2156250 / 683 = 3157`. Big-endian confirmed again, and the two independent
  paths agree.
- **`[18]` tracks `sensors` directly** (see the table above).
- `[21]` stays in the mid-30s, consistent with an idle discrete GPU.

### `[18]` vs `sensors`: why they agree at load but not at idle

Final verification on the P15 23, with the default (no conversion):

| | CLI `[18]` | `sensors` Package | delta |
|---|---|---|---|
| idle | 45 °C | 53 °C | 8 |
| load (4x `yes`, 20 s) | 87 °C | 87 °C | **0** |

This asymmetry is expected, not a bug: `sensors`' `Package id 0` is the CPU's
**internal core DTS**, while offset `[18]` is the EC's **package thermistor**.
At idle the cores leak enough heat that the DTS reads a few degrees above the
board sensor; under sustained load the two reach thermal equilibrium and
converge. The exact match at 87 °C is the decisive evidence: a conversion error
would not disappear at the high end.

**Expected agreement is therefore a few degrees at idle and near-exact under
load; do not "correct" the idle gap.**

### Three wrong answers before this one (worth recording)

1. **"Temperatures are at `[19..21]`, already Celsius."** Inferred from the
   reference doc's prose, never measured. `[19]` is 0 idle / 115 load - not a
   temperature.
2. **"Duty is at `[16..18]`."** Invented to explain the bytes around the first
   guess. No duty values appear in this reply at all.
3. **"The CPU byte needs `CalCPUTemp`, so apply the 47 W curve."** The offset
   `[18]` was right, but the conversion was not: it was applied without checking
   whether this CPU's `cpu.ini` entry actually matches. It does not, and the
   curve made the reading 15-30 °C worse.

Each was corrected by dumping the raw reply (`raw_status`) and comparing against
`sensors` **at two different temperatures**. The first two were caught by the
1 °C "GPU temperature" that never moved; the third by the idle and load readings
diverging in opposite directions.

**The lesson this section exists to record: offsets and conversions are separate
questions.** Getting `[18]` right said nothing about whether a curve belongs
there.

### What the implementation does now

- `FanStatus` exposes `cpu_temp_raw` plus `cpu_temp_c(tdp_class)`; the CPU byte
  is never presented as Celsius without naming the conversion.
- `TdpClass` carries the five vendor classes plus `Raw` (no conversion), which
  is the **default**.
- `clevod` reads `cpu_tdp_class` from its config; absent or unrecognised means no
  conversion, matching the vendor's unmatched-CPU behaviour.
- The CLI honours `CLEVO_TDP_CLASS` the same way.
- The kernel driver exposes `temp1_input` for the **GPU** only (direct Celsius)
  and returns `-EOPNOTSUPP` for the CPU channel; userspace applies any curve.
- A 0 temperature means "not reported" and is carried as `None`/`null` end to
  end, never as 0 °C.

## 7.1 Command 14 slope formula — corrected

The reference gave `Rnn = round((D(n+1) - Dn) / (T(n+1) - Tn) * 2.55 * 16)`
without saying whether `D` was a percentage or the raw `0..255` byte. Working it
through in the EC's units:

```
raw(p)  = p / 100 * 255                       (percentage -> wire byte)
Rnn     = round((raw(D(n+1)) - raw(Dn)) / (T(n+1) - Tn) * 16)
        = round((D(n+1) - Dn) / (T(n+1) - Tn) / 100 * 255 * 16)
```

Algebraically this is identical to the reference expression
(`/100 * 255 * 16 == * 2.55 * 16`), so the earlier concern that one or the other
was wrong by a factor of `100/d` was unfounded — they are the same formula. The
implementation now writes it in the raw-duty form so the units are explicit, and
a test pins it against an independently computed raw-space slope. The slope is
stored big-endian at `[14..31]` (`R1/R2/R3` for CPU, then GPU1, then GPU2).

**Only R2 is written, not all three.** R2 is the slope of the segment the write
fully specifies (`T2->T3`); R1 and R3 are derived from T1/T4, which command 14
does not carry and the EC owns. Sending our own values there would overwrite the
EC's with a slope computed from points it never received. The kernel driver's
encoder writes only R2, and the userspace encoder now matches it — it used to
write all three, which also blew up on a partly populated channel where
`T4 = 0` made `compute_slope` fail.

A fan whose middle two points are zero is "channel absent": its points and
slopes are left zero and the EC keeps its own curve, so a two-fan machine never
has to invent points for a fan it does not have. Note the test is on the
**middle** points, not all four — see §7.4 for why the first and last point can
legitimately be zero on a channel the EC only partly populates.

## 12. S5.6 read-only `acpi_call` backend

`AcpiCallTransport` (in `clevo-transport`) issues `_DSM` through
`/proc/acpi/call` but is hard-restricted:

- Only commands **12** and **13** are allowed (`READ_ONLY_COMMANDS`); every other
  command — including the write commands 14 and 121 — is rejected with
  `Unsupported` *before any I/O*.
- `write_app_settings` always returns `Unsupported`; `read_app_settings` too
  (no verified accessor).
- `writable()` returns `false`.
- The call string is built from the verified `ACPI_DSM_PATH` (`\_SB.DCHU._DSM`)
  and `DSM_GUID` constants:

  ```
  \_SB.DCHU._DSM b e424f293dcfbbf4badd6db71bdc0afad 0 <cmd> b<256 bytes>
  ```

Run it with:

```bash
sudo modprobe acpi_call
sudo target/debug/clevo-cc --transport acpi-call fan status
sudo target/debug/clevo-cc --transport acpi-call fan curve
```

The transport reads/writes `/proc/acpi/call` via a small internal hook so tests
can inject a fixed reply; the procfs path is exercised only on real hardware.

### 12.1 acpi_call integration quirks (all handled in code)

1. **Input length cap**: this DKMS build uses `BUFFER_SIZE = 256`, so a single
   write to `/proc/acpi/call` is limited to 511 characters. A full 256-byte
   payload (512 hex chars) cannot be sent. Read commands ignore Arg3, so
   `execute()` sends a one-byte payload (`b00`).
2. **Single read only**: `acpi_proc_read` serves the result once and then resets
   its buffer. More importantly, `read_to_end`/`read_to_string` observe an
   immediate EOF on this procfs file and return nothing, so the code uses a
   single `read()` into a fixed buffer.
3. **Truncated reply**: the `acpi_call` result buffer is 256 bytes, so a long
   `_DSM` reply is cut off before the closing `}`. `parse_reply` accepts both
   closed and truncated `{...` forms and strips a trailing NUL.
4. **Raw payload**: calling `_DSM` directly returns the bare 256-byte payload,
   not the DCHU `tag/len` record envelope the Windows bridge produced.
   `wrap_as_dchu_response` re-creates a single `tag == 0` record so the protocol
   layer is identical for both transports.

### 12.2 Successful live read

```
$ sudo ./target/debug/clevo-cc --transport acpi-call fan status
CPU rpm      : 1254
GPU1 rpm     : 0
CPU temp raw : 37
...
$ sudo ./target/debug/clevo-cc --transport acpi-call fan curve
fan count : 2
cpu : (40C,25%) (60C,36%) (80C,53%) (100C,100%)
```

## 13. S6 kernel driver — `_DSM` Arg3 shape (verified)

The `clevo-cc` out-of-tree driver (`kernel/clevo-cc`, GPL-2.0-only) binds
`ACPI\CLV0001` and calls `_DSM` with a real ACPI object, which `acpi_call`
cannot build.

**The Arg3 shape depends on the command family** (both verified live):

| Command family | Examples | Arg3 shape |
|---|---|---|
| `PK*` (reads) | 12, 13 | `Package { Buffer(256) }` — DSDT does `DerefOf(Arg2[0])` |
| `SCMD` (writes) | 121 | `Package { Integer(value) }` — DSDT does `ARGS = Arg2` and `Index()` |

Failure modes observed while finding this:

- Bare `Integer` for 121 → `AE_AML_OPERAND_TYPE` at `Index`:
  "Needed [Buffer/String/Package], found [Integer]".
- `Package { Buffer(256) }` for 121: `ToInteger` of a >8-byte buffer yields 0,
  so `ARGS` became 0 and the command silently did nothing.
- `Package { Integer }` for 121 works.

**Return codes**: the `SCMD`/`GCMD` families return the **command number**
itself on success (e.g. `0x79` for 121). `0x80000002` means unsupported. The
driver treats "return == function" as success.

**Fan mode** (`121` sub 1), matching the original Control Center fan page
buttons (`RB_FAN_*_Click` in `Page_system_monitor.cs`):

| value | button |
|---|---|
| 0 | auto |
| 1 | MAXIMUM (full speed) |
| 3 | silent |
| 5 | max-q |
| 6 | custom |
| 8 | slow/quiet |

Verified idle effect:

```
auto:  fan1_input = 3718
max:   fan1_input = 6108   (the machine's ~6k ceiling)
auto:  fan1_input = 3428
```

`fan_mode` sysfs reflects only what the driver has written this session; the
firmware does not expose the current mode reliably.

### 13.1 Performance mode (`121` sub 25) — verified

`perf_mode` accepts the four logical values; the firmware applies its internal
`APPM = {2,3,1,0}` mapping to the EC:

| value | mode |
|---|---|
| 0 | quiet |
| 1 | pwrsaving |
| 2 | performance |
| 3 | entertainment |

The DSDT gates the handler on `PSF4 & 0x04` and requires value `< 4`; bit 6
requests TurboFan and bit 7 requests DTT. All four plain modes were accepted
live (idle rpm varied 1817–2093), invalid input returned EINVAL, and no ACPI
errors were logged. TurboFan/DTT are reserved.

### 13.2 Driver surface (implemented vs. reserved)

`clevo-cc` exposes:

| Interface | Kind | Status |
|---|---|---|
| `hwmon fan1_input` / `fan2_input` | read | implemented (CPU, GPU1) |
| `hwmon temp1_input` | read | implemented (GPU1 °C); CPU `-EOPNOTSUPP` |
| `sysfs fan_mode` | rw | implemented: `auto`(0) / `quiet`(8) / `max`(1) / `maxq`(5) / `custom`(6) |
| `sysfs fan_curve` | rw | implemented: read (command 13) and write (command 14) |
| `sysfs raw_status` / `raw_curve` | read | diagnostic hex dumps of commands 12/13 |
| `sysfs perf_mode` | rw | implemented: `quiet`(0) / `pwrsaving`(1) / `performance`(2) / `entertainment`(3) |

`temp1_input` is the **GPU** and returns `-ENODATA` when the EC reports 0. The
CPU temperature channel is deliberately not registered: the raw byte at `[18]`
needs the vendor's `CalCPUTemp` curve, which is selected by the CPU's TDP class
and therefore belongs in userspace, where `clevod` applies it (see §10.4).

`raw_status`/`raw_curve` exist so a future firmware revision can be re-checked
byte by byte without rebuilding a debug module.

**Custom curve write (command 14) is implemented.** The `fan_curve` attribute
accepts the same per-fan point lines it emits:

```bash
echo "cpu: 0,0 55,102 75,178 0,0" | sudo tee /sys/devices/platform/CLV0001:00/fan_curve
echo custom | sudo tee /sys/devices/platform/CLV0001:00/fan_mode
```

It sends `Arg3 = Package { Buffer(256) }` (the `PK*` shape, same as command 13),
encodes `[2]=CPU.T2 [3]=CPU.D2 [4]=CPU.T3 [5]=CPU.D3`, then GPU1 at `[6..9]`,
GPU2 at `[10..13]`, and the big-endian slopes `R12/R23/R34` at `[14..31]`. The
duty written is the raw `0..255` byte. Writing does not itself select the custom
mode; `fan_mode` must be set to `custom` afterwards.

**Reserved, not implemented yet:**

- `fan_mode` value `3` (silent) — the DSDT branch for `121/1 = 3` is empty, so
  it is intentionally not exposed; it would do nothing on this firmware.
- **Fan offset (command 14 via `121/14`)** — verified ineffective under thermal
  protection; not exposed.
- **TurboFan (`121/25` bit 6) / DTT (bit 7)** — modifiers of the performance
  mode; reserved, not exposed. The plain performance modes (0..3) are
  implemented (see §13.1).
- **Mode persistence** — the driver only sends the EC command; persistence is
  handled by `clevod` (local TOML), not the kernel. `clevod` saves the fan mode,
  performance mode and the custom curve to its config after every successful
  write and replays them on startup (see §13.3).

### 13.3 Persistence

The original Control Center persists the fan mode to AppSettings (`SetAPPData`)
in addition to sending `121/1`. The driver only sends the EC command; on reboot
the EC returns to its own default, so persistence lives in `clevod`, not the
kernel.

`clevod` writes its versioned TOML file (`/etc/clevo-cc/clevod.toml`, schema v3)
after every successful `SetFanMode` / `SetPerfMode` / `SetCurve`, and
`apply_saved` replays them on startup. The saved curve is written **before** the
`custom` mode is selected, and a curve that fails to write leaves the mode
unchanged rather than pointing `custom` at an empty table. Startup replay does
not rewrite the file it just read. Saving merges into the config that was
loaded, so hand-edited fields (`cpu_tdp_class`, `apply_on_start`) survive.

Because the EC forgets the curve on power loss, this is what makes a custom
curve survive a reboot: the daemon re-sends command `14` and then `121/1=6`.
A daemon-only restart hides the problem (the EC still holds the curve); a full
reboot exercises it.

**Verified on the reference machine (2026-09-27).** After a curve was written and
the config saved, the machine was powered off. On the next boot, with `clevod`
not yet running, `fan_curve` read back the factory values (`cpu: 40,63 60,91
80,135`), confirming the EC does forget across power loss. Starting `clevod`
rewrote it to the saved curve (`cpu: 40,63 70,64 90,153`), i.e. command `14`
followed by `custom`, with no `could not re-apply` warning. `perf_mode` was
verified the same way: the module had reloaded (`perf_mode_set` reset), and the
daemon still restored `performance`.

Persisting to EC AppSettings (`page 0..7`) instead of, or in addition to, the
local file remains unimplemented: there is no verified `_DSM` accessor on this
machine yet (see §11).

**Factory-curve snapshot.** The UI's "restore default" needs the curve the
machine shipped with, and there is no command that restores it once a custom one
has been written. The daemon captures it opportunistically instead, and the
`FactoryCurve` D-Bus property serves it (`""` when not captured). The rule is a
comparison, not a flag:

- On a **cold boot** the EC has forgotten the saved curve and reports the shipped
  table. It differs from what the config has saved, so it is captured.
- On a **warm restart** the EC still holds the curve the daemon itself wrote, so
  what it reports describes the same state as the saved curve. That is not the
  factory table and is not captured; the default stays unknown rather than being
  faked.

"Same state" is **not** equality. Command `14` carries only the middle two points
of each fan, so a genuine read-back after a write keeps the EC's own T1/T4 and
never equals the saved curve - comparing whole curves would call every warm
restart a cold boot and record the user's curve as the default. The comparison is
`FanCurve::same_writable_state`: the middle two points of each channel the write
touches (a channel whose middle points are both zero is skipped by the write and
not compared).

Capturing also happens on the way into the first curve write, which covers a
machine whose config has no curve yet. The read used for the snapshot does not
populate the `FanCurve` cache, so the property continues to reflect the EC only
after an explicit `GetCurve`.

### 13.4 The `fan_curve` text protocol, read vs. write

The `fan_curve` attribute is a small text format, and the read and write sides
do **not** accept the same lines. Two bugs came from assuming they did.

**Read** (`fan_curve_show`) emits a metadata line plus one line per fan:

```text
fan_count=2 kb_type=6
cpu: 40,63 55,102 75,179 100,255
gpu1: 40,63 60,115 80,191 99,255
gpu2: 0,0 50,100 70,170 0,0
```

Duty here is the EC's raw `0..255`, and all four points appear.

**Write** (`fan_curve_store`) parses line by line, and for every line it
**requires a `:` before it looks at the line's name**. That ordering matters:
`fan_count=2` has no colon, so echoing a read straight back was rejected with
`-EINVAL` before any channel was examined. Every daemon-driven curve write
failed this way, while `scripts/curve-test.sh` passed because it writes sysfs
directly and never goes through the userspace encoder that added the line.

The store side now recognises `fan_count=` / `kb_type=` before demanding a
separator, and the transport no longer emits a line the write does not need. A
test checks every emitted line for the colon the kernel wants, so the two sides
cannot drift apart unnoticed again.

The write accepts one channel per call. Only the named channel changes; the rest
keep the EC's values, which is why the driver reads before it writes (§7.2b).

## 14. PolicyKit authorization — verified on real hardware

Tested on a COLORFUL P15 23 running CachyOS with polkit 127, `clevod` on the
system bus using the driver backend (writable).

### 14.1 D-Bus signatures that actually work

- `CheckAuthorization((sa{sv})sa{ss}us)` — the subject is the **struct**
  `(sa{sv})`, not a bare `a{sv}`; a bare map is rejected with
  `InvalidArgs: Type ... does not match expected type ((sa{sv})...)`.
- The details argument is `a{ss}` (string→string), not `a{sv}`.
- The reply is `(bba{ss})` (authorized, challenge, details); decoding it as
  `a{sv}` fails with a signature mismatch.
- The `unix-process` subject needs a **real start time** (22nd field of
  `/proc/<pid>/stat`), not `0`.

### 14.2 Results

| Case | Result |
|---|---|
| action not installed | deny (no error) |
| action installed, explicit allow rule for the user | allow, hardware changed (2087 → 6074 rpm) |
| rule disabled, no temporary authorization | `Access denied`, hardware unchanged |
| root caller | allowed by the root-only fallback when polkit is unreachable |

### 14.3 `AllowUserInteraction` behaviour (re-investigated)

An earlier test suggested flag 1 (`AllowUserInteraction`) authorized an
unix-process subject with no agent and no matching rule. Re-testing with all
temporary authorizations revoked shows that was a **stale temporary
authorization** (`polkit.temporary_authorization_id`, `tmpauthz*`), not a
property of the flag:

- flag 0 (no interaction): returns `authorized=false` immediately
  (`polkit.result=auth_admin_keep`) — a clean denial.
- flag 1 (interaction): **blocks** waiting for an authentication agent, and only
  succeeds if one is reachable.

Interactive prompting is therefore safe to enable. Because a blocked call would
otherwise hang the daemon when no agent exists (headless systems), the authorizer
sets flag 1 and wraps the call in a 60 s `tokio::time::timeout`; on timeout it
treats the result as "authority unavailable" and applies the root-only fallback
(so a non-root caller is denied rather than left waiting).

### 14.4 Interactive prompt verified end to end

With a real authentication agent running (verified on KDE/GNOME-class agents;
these two desktops are the supported targets), a non-root D-Bus call to
`SetFanMode`:

1. resolves the caller to a valid `unix-process` subject
   (`GetConnectionUnixProcessID` + the pid's `/proc/<pid>/stat` start time),
2. reaches PolicyKit, which prompts the user,
3. after the correct password returns `authorized=true` and applies the write
   (verified: `auto` -> `max`, hardware changed).

A second write is not prompted again while the temporary authorization from
`auth_admin_keep` is retained. When no agent is present the call blocks and times
out, and the root-only fallback denies a non-root caller.

The caller is resolved to a login session via logind (`GetSessionByPID`, with a
`ListSessions` fallback for short-lived callers) and PolicyKit is given a
`unix-session` subject when possible, so `auth_admin_keep` can be scoped to the
session. Whether a second write is reused without a prompt depends on the
desktop's agent; KDE and GNOME are the supported targets.

### 14.5 Bus policy

The D-Bus policy must **allow** unprivileged callers to send the write methods
so they can reach the daemon's PolicyKit gate. Denying writes in the bus policy
would prevent any authentication prompt from ever appearing. Authorization is
enforced by PolicyKit inside the daemon, not by the bus.

## 15. WebKitGTK on the NVIDIA proprietary driver — `Gdk Error 71` (verified)

Host: **COLORFUL P15 23**, RTX 4060 Laptop (Ada) on the **NVIDIA proprietary
driver 610.57.04**, WebKitGTK **2.52.5**, KDE Plasma on Wayland.

### 15.1 Symptom

The Tauri UI never reaches the first frame. GTK aborts during toolkit startup:

```
Gdk-Message: Error 71 (Protocol error) dispatching to Wayland display.
```

It reproduces on **every** compositor and session type (KDE, GNOME, wlroots;
Wayland and X11), so the wlroots-specific notes in
[`support-matrix.md`](support-matrix.md) §5.4 are not the whole story. The
failure is in WebKit's EGL/GBM buffer allocation, not in the compositor: with
the proprietary driver WebKit cannot obtain a valid GBM buffer format and takes
down the process before mapping the window.

### 15.2 Two environment switches, very different blast radius

| Variable | Effect |
|---|---|
| `WEBKIT_DISABLE_DMABUF_RENDERER=1` | Tear down the whole DMA-BUF renderer, **including the accelerated compositor**. The app starts, but `backdrop-filter` stops working (cards render too transparent) and painting falls back to CPU. |
| `WEBKIT_DMABUF_RENDERER_FORCE_SHM=1` | Keep the GL compositor; only the buffer **transport** is switched to shared memory. The GBM allocation is bypassed, so the startup crash disappears **while hardware acceleration and blur stay enabled**. |

`WEBKIT_DMABUF_RENDERER_DISABLE_GBM=1` and `..._BUFFER_FORMAT` exist too but did
**not** fix the crash here (`DISABLE_GBM` reproduced `Error 71` unchanged;
`FORCE_SHM` was the only switch that both started and kept acceleration).

### 15.3 Decision

The UI backend (`ui/src-tauri/src/prefs.rs::apply_launch_env`) and
`scripts/run-ui.sh` **always** set `WEBKIT_DMABUF_RENDERER_FORCE_SHM=1` unless it
is already present in the environment. This is a workaround for the driver, not
a policy choice: it is harmless on drivers that do not need it, and it keeps the
frosted-glass dashboard accelerated.

The Settings → Compatibility "software rendering" switch is retained only as a
heavier fallback for other broken drivers; it selects the
`WEBKIT_DISABLE_DMABUF_RENDERER=1` sledgehammer and is no longer the default.

Verification: a minimal WebKitGTK 4.1 page (Gtk + WebKitWebView) crashes with
`Error 71` under the defaults, stays up with `FORCE_SHM=1`, and still returns a
WebGL context (so the GPU path is alive) under `FORCE_SHM=1`.

### 15.4 The NVIDIA exit crash (web process `eglTerminate`)

Same host, driver bumped to **615.71.09**, WebKitGTK **2.52.6**. The UI starts and
renders fine, but closing it dumps a core:

```
PID: 23825 (WebKitWebProces)   TID: 23932 (SkiaGPUWorker)
Signal: 11 (SEGV) si_code: SEGV_MAPERR
#0 libnvidia-eglcore.so.615.71.09 + 0x707419
#1-#6 libwebkit2gtk-4.1.so.0
#7 __call_tls_dtors (libc.so.6)
```

and the main thread:

```
#2 libnvidia-glsi.so.615.71.09 + 0x40155
#3 _nv004glsi
...
#18 exit (libc.so.6)
```

**This is not the §15.1 bug under a new stack trace**, and `FORCE_SHM` does not
cover it: it reproduces with and without `WEBKIT_DMABUF_RENDERER_FORCE_SHM`.

#### Root cause (measured)

The web process crashes *while exiting*, in the EGL teardown that the TLS
destructors run. It is not a leak in the app and not about orphaning: the process
is already inside `do_exit` when the crash happens.

Watching the web process right after the window closes:

```
t=0.0s 704035:I ppid=850 thr=28 wchan=do_exit
t=0.5s 704035:I ppid=850 thr=28 wchan=do_exit
...
t=5.0s 704035:gone
```

It sits in state `I` (idle) on `do_exit` for ~5 s with 28 threads winding down.
Letting it finish makes the crash *more* likely, not less — waiting for the
children to exit on their own produced 2 coredumps where cutting them off
produced 0. So there is nothing the parent can do on the way out: any run of the
normal teardown hits it.

#### Fix

Keep Skia off the GPU for the web process (`WEBKIT_SKIA_ENABLE_CPU_RENDERING=1`,
set by `ui/src-tauri/src/prefs.rs::apply_launch_env`). The GPU state that
`eglTerminate` trips over is then never set up.

Measured on the real app, window closed, children allowed to finish exiting:

| Env | Coredumps |
|---|---|
| default | **8/8** |
| `WEBKIT_SKIA_ENABLE_CPU_RENDERING=1` | **0/8** |

The accelerated compositor stays up, so the frosted `backdrop-filter` cards are
unaffected. Screenshot diff of the running UI (1600x900) against the default:

| Comparison | RMSE |
|---|---|
| default vs `SKIA_ENABLE_CPU_RENDERING` | **2.0 %** (visually identical) |
| default vs `WEBKIT_DISABLE_DMABUF_RENDERER` | 4.6 % (blur visibly gone) |

Candidates that also stop the crash but cost more: `WEBKIT_DISABLE_COMPOSITING_MODE=1`
(0/4 coredumps) and `WEBKIT_DISABLE_DMABUF_RENDERER=1` (0/4) — both disable the
accelerated compositor, so the glass effect is lost.
`WEBKIT_HARDWARE_ACCELERATION_POLICY=NEVER` and `FORCE_SHM` do **not** help
(2/2 crashes each).

Counted by how many NVIDIA fds the web process holds: 5 with the GPU teardown
present (crashes) versus 2 for the CPU paths (clean).

#### Guard

`scripts/check-webview-teardown.sh` reproduces this without hardware: it starts
the app, records its WebKit children, closes the window, lets them exit, and fails
if any child outlives the app or any coredump appears. Run it after any change to
the UI's launch environment or to its WebKit/Tauri dependencies.

#### What does *not* work

- **`WEBKIT_EXEC_PATH` helper wrappers** (with `WEBKIT_QUIT_FAST=1`). The
  variable does not exist on WebKitGTK 2.52.6 — the library only reads
  `WEBKIT_DISABLE_DMABUF_RENDERER`, `WEBKIT_DMABUF_RENDERER_*`,
  `WEBKIT_INJECTED_BUNDLE_PATH`, `WEBKIT_PROCESS_MODEL_*`, `WEBKIT_GST_*` and
  friends — and its helper directory `/usr/lib/webkit2gtk-4.1` is hardcoded.
  Children were launched straight from there and ignored the wrappers.
  `LD_PRELOAD` is not an alternative: `ld.so` does not pass it to re-exec'd
  helpers.
- **Closing the WebView from a `WindowEvent` hook** (`CloseRequested` or
  `Destroyed`). Both fire too late or are irrelevant; the child still runs its
  teardown and crashes.
- **Waiting for the children before exiting.** They crash on their own schedule,
  and waiting made it worse (2 crashes vs 0 when cut short).

## 16. 键盘 RGB HID / RGB15（实现与本机探测结论）

二期键盘 RGB 按硬件分成两条后端。存在 ITE 829x 控制器时，
`clevo-transport::keyboard` 走 USB HID；本机 COLORFUL P15 23 的内置键盘则由
ACPI/DCHU RGB15 后端控制。USB HID 后端按 `048d:8910` 枚举设备，并发送 16 字节
feature report：

```text
[0] = 0xcc       report id
[1] = command
[2..5] = command data
[6..15] = 0
```

已根据 `ControlCenter-RE/native/perkey_api.c` 和 `PerkeyKB.cs` 实现并测试：

- 单键静态颜色：`command=1`，`key=(row << 5) | col`，后跟 RGB；
- 静态/波浪模式：`command=0`，模式数据 `12` / `4`；其他效果字尚未还原，因此
  USB HID 后端只上报 `off`/`static`，不猜测未验证的模式；
- 亮度：`command=9`，厂商工具只用过 `0,2,4,6,10` 五个字节；统一的 `0..100`
  百分比按最近值吸附到这五个字节，不会驱动到厂商未用过的值；
- 清除/关闭：`command=9,data=0`；
- USB HID 机型支持 6×20 单键布局和左/中/右/全部分区；
- 配置写入 `/etc/clevo-cc/clevod.toml`，schema version 为 `5`（v4 的 `0..4`
  亮度会在加载时迁移为百分比）；
- `99-clevo-cc.rules` 给 `hidraw` 设备添加 `uaccess`，规则号保持在 73 之前。

本机实测补充（2026-09-28）：`clevo-cc fan curve` 报告 `kb_type=6`，对应原厂
枚举 `RGB15Color`；但 `lsusb` 中没有 `048d:8910`，内置键盘由 i8042 提供，现有
`hidraw` 设备也没有 ITE 829x 控制器。因此本机不是前述 USB HID 路线。

原厂 `RGBKB` 的持久化颜色、模式、亮度位于 `AppSettings page 2`（由
`AcpiBridge.sys` `FUN_140006a4c` 经 `IOCTL 0x32240C` 保存在 Windows 驱动注册表
4096 字节 `REG_BINARY` 值 `AppSettings` 中，并非 EC/ACPI 持久存储；Linux 侧等价
持久化由 `/etc/clevo-cc/clevod.toml` 与启动/唤醒重放完成）。本机 DSDT 的
`SCMD(0x67)`（十进制 103）包含实时 RGB15 写入分支，支持 `0xF0/0xF1/0xF2 + BGR`
路径；但本机 `kb_type=6` 只有一个物理 RGB 通道，实际只有 `0xF0` 生效，`0xF1/0xF2`
不对应可独立控制的灯区。`0xF40000xx` 对应亮度/关闭；原厂状态开启值为
`0xE0071007`，关闭值为 `0xE0000007`。内核驱动现通过命名的 `keyboard_rgb`
sysfs 节点暴露单区操作；它不暴露任意 `_DSM` 整数写入。
`RGBKB.SetMode()` 的 `kb_type=6/22` 分支还给出一整套原生灯效字：`random`
= `0x70000000`、`dance` = `0x80000000`、`tempo` = `0x90000000`、`flash`
= `0xA0000000`、`wave` = `0xB0000000`、`breath` = `0x1002A000`、`cycle`
= `0x33010000`；`static`（Mode 1/8）不发送灯效字，只是重新写入持久化颜色。

**但这些灯效字在本机的单区 EC 上不产生动画（2026-09-30 实测）。** DSDT 里
`SCMD(0x67)` 确实按高 4 位分派这些子命令（`0x7..0xB` 走 `ECMD(0xC4,00,n)`，
`breath` 走 `ECMD(0xC4,03,02)`，`cycle` 走 `ECMD(0xC4,06,01,03)`），命令也被
ACPI 接受；可无论按原厂顺序（状态字最后）还是此前测试用的**裸发单个命令字**，整块键盘都只有静态颜色，
没有任何流动、呼吸或闪烁。原厂工具自己也没有给这台机器这些灯效：其
`Page_LED.Init_UI()` 在 `case 6`（本机 kb_type）里 `Remove(SP_RB_Keyboard_RGB)`、
只勾选 `RB_LEDMode_White`，而多区机型（`case 2`）才保留灯效面板。因此
`kb_type=6` 的可用能力就是**静态颜色 + 亮度 + 开关**；驱动与 daemon 只上报
`off`/`static`，UI 也只渲染这两项，不再显示实际无效果的灯效。旧版诊断口
和瞬时帧写入路径不再由当前驱动、daemon 或 UI 暴露。
同时注册标准 LED class 节点 `clevo::kbd_backlight`，让 KDE/PowerDevil 等
桌面组件可以通过标准 `brightness` 文件调节原始 `0..191` 亮度；命名 `keyboard_rgb`
接口与 daemon/D-Bus 使用统一的 `0..100` 百分比（`100` = EC 上限 `191`），因为该
RGB15 通道是模拟量，不必再量化成厂商的五档。RGB 颜色和模式仍使用 `keyboard_rgb`
命名操作。单区 EC 只实现静态颜色/亮度/开关，不实现可动画的灯效（见上），因此
内核与 UI 只暴露 `off`/`static`。
实测直接发送 `192..255` 与 `191` 亮度相同，确认该机 EC 的有效亮度上限为 `191`。
正式颜色写入仍会在 F0 单区上执行 24 步、约 0.3 秒的软件渐变；这不改变单区硬件
能力，也不影响 `probe` 原始诊断命令。在进入 `static` 或写入非零亮度、颜色时，驱动还发送原厂的
`121/24 = 0` 关闭 RGB 睡眠定时器，避免固件中已有的 30 秒定时器把实时灯效关闭；
该操作不等价于 AppSettings 持久化写入。

daemon 现在单独报告固件 `kb_type` 与实际可写后端：使用 `--driver` 且内核模块
提供 `keyboard_rgb` 时，本机启用 `acpi-dchu` 单区控制；没有该节点时仍明确报告
“固件支持 RGB15、没有已验证 Linux 写入通道”。发现真实 `048d:8910` 时则启用
USB HID 逐键控制。

截至 2026-09-29，本机已确认命令会使整块键盘变色；这符合该机型单区 RGB15
硬件，而不是三区协议失败。按 `docs/install.md` 完成的可逆手测中，静态红色保持
35 秒未熄灭，说明实时 RGB15 控制和睡眠定时器关闭路径均已验证。

## 17. Battery and desktop power (2026-10-11)

The standard power_supply read on COLORFUL P15 23 reported BAT0 present,
capacity 100, status Full, cycle_count 0 and external power online. The matching
full/design capacity ratio yielded about 62.8% health. The health label and both
charge_control_start_threshold / charge_control_end_threshold nodes were absent.
The initial standard-interface implementation therefore could not control charging.
The local DSDT subsequently confirmed a separate native FlexiCharger interface:
PK04 selector 30 returns BAEE>>1, BSCP, BTCP at offsets 0/1/2 and allowed
start/end percentages at offsets 16..31 / 32..47. Selector 31 takes the enabled
flag, start and end at payload offsets 1/2/3, then submits EC command 0xCB.
Both are `_DSM` function 4 with Package { Buffer(256) }. This matches the
vendor PageFlexiCharger Load_Preference and SetFlexiCharger methods; neither
AppSettings pages nor raw EC access are needed.

The new named flexicharger sysfs control verifies nonempty ordered allowed-value
lists, state and percentages, binds the ACPI BAT0 sibling to the matching
power_supply, serializes writes and confirms/recoveries with selector 30. Driver
helper tests emulate malformed/empty replies, invalid percentages, partial failure,
clamping and failed recovery. The first live acceptance read confirmed BAT0,
disabled state, 95/100 and
the expected allowed lists. The first live write returned EINVAL and the
configuration remained unchanged: formatted Rust writes had submitted separate
fragments to the sysfs store callback. The daemon now formats a complete command
before writing, with a per-write parser regression test covering enable and restore.
On 2026-10-11 the user successfully applied enabled=1/start=40/end=80 via D-Bus
and confirmed the same values through sysfs. A subsequent read reported 99%,
kernel status Not charging and current 0; UPower reported fully-charged and 0 W,
matching the KDE fully-charged text. Selector 30 reads firmware variables, not
an independent EC acknowledgement. Native read/write and the current noncharging
state are confirmed; a complete charge cycle demonstrating the stop/restart
thresholds and reboot replay still requires acceptance testing (see power.md).

The new platform_profile provider uses the verified 121/25 logical values:
quiet=0, low-power=1, balanced=3, performance=2. Both GCMD gates are checked
before registering or writing. The real driver compiled against the local
7.2.9-arch1-1 headers; an extracted-helper firmware mock covers all four mappings,
unknown initial state, rejected gates and failed writes. With the new module
installed, the live power snapshot reported the clevo-cc provider, performance
and all four choices. The KDE desktop power service was unavailable during
that initial check, so the provider readback did not establish desktop switching.

### 17.1. KDE desktop power acceptance (2026-11-25)

On COLORFUL P15 23 with Arch Linux and power-profiles-daemon 0.30, the daemon
still showed `PlatformDriver: placeholder` after a driver upgrade. Restarting
the desktop power service after the Clevo provider was available selected
`PlatformDriver: platform_profile`. Its initial `balanced` setting was
reflected in the kernel, in the daemon's D-Bus `PerfMode` (`3`), and in the
saved `perf_mode = 3`.

The user then confirmed both directions of the [acceptance procedure](power.md):
KDE → Control Center for power-saver and Control Center → KDE for balanced.
This confirms KDE on this machine; GNOME and the FlexiCharger charge-cycle and
reboot tests are still pending.

### 17.2. FlexiCharger live comparison (2026-11-25)

The user compared two enabled windows with AC online and BAT0 reporting 93%
in both samples. With the 80–90% window, BAT0 reported `Not charging` and
`current_now=0`. With the 95–100% window, it reported `Charging` and
`current_now=506000` µA. This confirms that changing the window affects actual
charging. It does not establish natural threshold crossings with the window
held fixed.

### 17.3. FlexiCharger reboot replay and disable recovery (2026-12-13)

On COLORFUL P15 23 (`7.3.8-arch1-1`, BIOS `1.07.09COLO1`), the user switched
FlexiCharger from `enabled=0/start=95/end=100` to `enabled=1/start=80/end=90`
via D-Bus and rebooted. After reboot, `/sys/devices/platform/CLV0001:00/flexicharger`
confirmed `enabled=1`, `start=80`, `end=90`, and `journalctl -u clevod -b`
reported zero replay errors. Subsequently, with `AC/online=1` and
`BAT0/status=Not charging` (`current_now=0`), restoring
`--start 95 --end 100 --enabled false --apply` promptly returned the battery to
`status=Charging` with `current_now=897000` µA (`voltage_now=16340000` µV).
Natural fixed-window threshold crossings remain untested due to the aging test
battery (~62.8% health, prone to voltage sag under battery discharge load).

## 18. Graphics MUX

The `clevo-cc` driver probes MUX capability generically via `CLV0001` DCHU
`_DSM` function 4 (`PK04`, `Package { Buffer(256) }`):
1. Selector `0x08` (BIOS feature table `wmi_4_sub8`) must return version v1.0
   (`[0]=0x01, [1]=0x00`) with byte 18 bit 0 (`CCF0` bit 24,
   `SupportMSHybrid_dGPU_iGPUSwicth`) set.
2. Selector `0x15` must return a valid boot mode (`1..3`) included in reply
   byte 1's supported mask (`& 0x07`) with at least two switchable modes.

When both checks pass, `mux_status` is exposed read-only. Switching via
`mux_mode` (selector `0x16`, which writes `PRM0=0x1B, SSMP=0xC0`) is enabled
automatically on verified models (`COLORFUL` / `P15 23` / `P15 23`, independent
of BIOS version — DSDT inspection confirmed identical `PK04` `0x08`/`0x15`/`0x16`
and `RPM1/2/3` layouts on both `1.07.04COLO2` and `1.07.09COLO1`), and can be
explicitly unlocked on other matching models via `clevo_cc.force_mux=1`. The
driver serializes reads and writes and checks the requested mode against the
firmware mask before submitting it.

On this firmware the mask is `0x06`. Bit 0 corresponds to mode 1, so the
firmware offers `discrete` (2) and `hybrid` (3). The bit for `integrated`
(1) is clear.

`GetMuxStatus()` returns three D-Bus bytes (`yyy`) in the same order as
`/sys/devices/platform/CLV0001:00/mux_status`.

| Field | Meaning |
|---|---|
| `current_mode` | Firmware mode in use for this boot |
| `supported_mask` | Supported modes, shown in decimal by `busctl` and sysfs |
| `requested_mode` | Last target submitted during the current driver binding. `0` means unknown. |

`SetMuxMode(s)` submits a mode name after PolicyKit checks
`org.clevo.CC.set-mux-mode`, records an audit entry (`target = clevod::audit`,
including caller `uid`/`pid`, `from_mode`, and `target_mode`), and persists
`mux_pending` in `/etc/clevo-cc/clevod.toml` (schema 8). On the next boot,
`clevod` compares `mux_status.current_mode` against `mux_pending`: if the target
applied, `mux_pending` is cleared; if the firmware booted into another mode, a
startup audit warning and `doctor`'s `driver.mux_pending` check report it.

Use the CLI (recommended, dry-run by default) or `busctl` directly:

```bash
clevo-cc --transport dbus mux status
clevo-cc --transport dbus mux set hybrid --apply
clevo-cc --transport dbus mux set discrete --apply
```

The firmware applies the target on reboot. To cancel a pending change before
reboot, submit the current boot mode (this also clears `mux_pending`).

### Recovery if a graphics switch causes a blank screen

1. **Switch to a Linux TTY (`Ctrl+Alt+F3`) or connect over SSH**, then submit
   `hybrid` through the daemon (or directly as root if `clevod` is stopped) and
   reboot:
   ```bash
   clevo-cc --transport dbus mux set hybrid --apply && sudo reboot
   # Fallback without clevod (requires root):
   echo 3 | sudo tee /sys/devices/platform/CLV0001:00/mux_mode && sudo reboot
   ```
2. **Firmware fallback (no OS boot required)**: enter InsydeH2O BIOS Setup (`F2`)
   and switch `Graphics Switch` / `MSHybrid` back to hybrid (or load Setup
   Defaults), then save and reboot.

### Hardware verification

On Arch Linux with kernel `7.3.5-arch1-1`, both directions were tested with
`clevod`'s system D-Bus methods. The user read `GetMuxStatus` before and after
each reboot and checked PCI device enumeration and the DRM eDP connectors after boot.

| Transition | After submission | After reboot | PCI GPUs after reboot | Connected internal eDP |
|---|---|---|---|---|
| Discrete → hybrid | `yyy 2 6 3` | `yyy 3 6 0` | Intel `0000:00:02.0` and NVIDIA RTX 4060 `0000:01:00.0` | Intel `0x8086` |
| Hybrid → discrete | `yyy 3 6 2` | `yyy 2 6 0` | NVIDIA RTX 4060 `0000:01:00.0` | NVIDIA `0x10de` |

In hybrid mode, a separate OpenGL check used Intel by default and NVIDIA with
`prime-run glxinfo -B`. On 2026-12-13 (`7.3.8-arch1-1`, BIOS `1.07.09COLO1`),
external DP output in hybrid mode was verified live:
- `card2-eDP-2` (internal panel): `connected` on Intel `0000:00:02.0` (`0x8086`).
- `card1-DP-1` (external DP): `connected` directly on NVIDIA `0000:01:00.0` (`0x10de`), confirming the external DP output is hardwired to the dGPU and usable in hybrid mode.
- With the external DP monitor attached, `/sys/bus/pci/devices/0000:01:00.0/power/control` was `auto` and `runtime_status` stayed `active` (expected while the dGPU drives an active external display). After unplugging the external DP monitor and letting the dGPU idle, `runtime_status` transitioned to `suspended`, confirming NVIDIA Runtime D3 works in hybrid mode.

On Arch Linux with kernel `7.3.7-arch1-1` and BIOS `1.07.09COLO1` (2026-12-12),
the generic probe path was also verified live: `clevo-cc` matched `PNP0C09` EC
`RPM1`/`RPM2`/`RPM3` against command 12 (`direct fan_periods verified against
command 12 (1344,0,0)`), passed both `PK04/0x08` and `PK04/0x15` checks, exposed
`fan_periods`, `mux_status` (`3 6 0`), and `mux_mode`, and `clevod` ran 2000 ms
direct fan-period polling with steady `gpe6E`.

Use the following commands to read the boot mode and inspect the display
topology after reboot.

```bash
busctl --system call org.clevo.CC /org/clevo/CC org.clevo.CC GetMuxStatus
lspci -Dnn | awk '/VGA compatible controller|3D controller|Display controller/'
for connector in /sys/class/drm/card*-eDP-*; do
    [[ -r "$connector/status" && -r "$connector/device/device/vendor" ]] || continue
    device=$(readlink -f "$connector/device/device")
    printf '%s status=%s pci=%s vendor=%s\n' "${connector##*/}" \
        "$(<"$connector/status")" "${device##*/}" "$(<"$device/vendor")"
done
```

[Desktop controls](desktop-ui.md#显卡模式mux) · [Installation and status checks](install.md#显卡模式mux)

## 19. EC Mode 4 (`121/25 = 0x42`) and H2RAM (`0x6B`/`0x73`) readback

### 19.1 `121/25` bit 6 and EC Mode 4

In `DCHU._DSM` / `SCMD`, `121/25` splits `value` into `Local2 = value & 0x3F`
(validated `< 4` under the existing `PSF4 bit 2` + `cmd 16 bit 0` gates),
bit 6 (`0x40`, EC Mode 4 / Boost), and bit 7 (`0x80`, Intel DTT manual flag,
left `0` on Linux). Sending `0x42` (`66`, `performance | BIT(6)`) keeps the
Performance BIOS/SMM/NVPCF power tables (`Local2 = 2`) while sending `0xD8 0x01
0x04` to the EC:

- Bypasses the EC's hardcoded 180 W `_Q6C` throttle event (which otherwise clears
  `ACBT` and drops GPU `enforced.power.limit` from 140 W back to 85 W after ~6 s
  above 180 W `Psys`). **Requires a 230 W+ power adapter.**
- Enables the EC's stronger Boost fan curve when `fan_mode = auto`.
- Never send bare `4` (`0x19000004`); firmware rejects `(4 & 0x3F) < 4` with
  `0x80000002`.
- `ECPM = { 0x03, 0x02, 0x00, 0x01, 0x02 }` maps EC Mode 4 back to logical
  Performance (`2`) across AC events.

### 19.2 Two-step H2RAM readback (`0x6B` + `0x73`)

Both `Device (DCHU)` and `Device (WMI_)` implement a two-step H2RAM read of
`EC_RAM[0x0100..0x01FF]` (physical `0xFE0B0100 + offset`):

1. `_DSM` function `0x6B` (107, `SCMD`): `Package { Integer(0x000000D9) }` stores
   offset `0xD9` and size shift `0` (1 byte) into `DCHU.INDX`, returning `0x6B`.
2. `_DSM` function `0x73` (115, `GCMD`): `Package { Buffer(256) }` maps
   `OperationRegion(RH2M, SystemMemory, 0xFE0B01D9, 1)` and returns `Buffer(4)`
   with `EC_RAM[0x01D9]` in byte 0 (no EC `0xB1` command, no `gpe6E` bursts).

Both calls share `DCHU.INDX` and are serialized under `cc->perf_lock` in
`clevo-cc`. Upper bits differ between OSes (`0x84`/`0x81` on Linux vs
`0x94`/`0x91` on Windows), so decoding uses `raw & 0x0D` while rejecting `0x00`
(`ECOK == 0` fallback) and `0xFF`: `0x00` → `entertainment`, `0x01` → `mode4`,
`0x04` → `performance`, `0x08` → `quiet`, `0x0C` → `pwrsaving`. When probe-time
verification succeeds, `clevo-cc` exposes read-only `ec_perf_reg` (`0x81 mode4`)
and uses it as a cold-boot fallback for `perf_mode` and `platform_profile`
before the first write.

### 19.3 Live verification (2026-12-12, `1.07.09COLO1` / `7.3.8-arch1-1`)

- **H2RAM readback & toggle (`acpi_call`)**: `0x84` (`& 0x0D == 0x04`) →
  `0x19000042` (`0x79`) → `0x81` (`& 0x0D == 0x01`) → restore `2` → `0x84`.
- **230 W stress comparison (`nvidia-smi` + RAPL `psys`)**: under `0x84`,
  crossing 180 W `Psys` triggered `_Q6C` and pinned GPU `enforced.power.limit`
  at `85.0 W` (`GPU 85.1 W`, `CPU 36.4 W`, `PSYS 162.1 W`, `GPU 62.2 °C`, no
  thermal throttling). Under `0x81`, sustained `250 W` `Psys` (`~73 W` CPU +
  `~140 W` GPU) held `enforced.power.limit = 140.0 W` continuously (>9 s) with
  GPU at `80.3–81.0 °C` and Boost fans at ~5950 RPM.
- **Custom fan curve independence (S3 → Option A)**: switching `custom` → `0x42`
  left command-13 curve points unchanged and kept fans on the custom curve
  (`GPU1 4295 @ 42 °C → 4038 @ 41 °C`); switching `fan_mode = auto` in Mode 4
  kept `EC[0x01D9] = 0x81` and engaged the EC Boost curve (`GPU1 4889 @ 40 °C`);
  re-applying `custom` in Mode 4 kept `0x81` and returned `GPU1` to the custom
  curve (`3823 @ 39 °C`).
- **AC unplug/replug**: unplugging and reconnecting the 230 W adapter kept
  `EC[0x01D9] = 0x81`, `platform_profile = performance`, with no spurious
  `clevod` writes.
- **End-to-end installed acceptance (`clevo-cc` + `clevod` + CLI + Electron UI)**:
  module load probed `EC H2RAM perf register available (0x81 -> mode4)` with no
  cold-boot `platform_profile` read error; `profile set 66 --apply`,
  `clevod.toml` (`perf_mode = 66`), `doctor` (`driver.ec_perf_reg`), UI `Boost`
  and tray `增强` all matched; KDE's `Performance` slider exited Mode 4 back to
  `0x84 performance`; cold boot (S5) and `systemctl suspend` resume both
  preserved `mode4` / `0x81 mode4`, with `clevod` logging `PrepareForSleep(false)`
  2 s replay and 15 s delayed H2RAM recheck (`confirmed EC state mode=66`).

See [docs/mode4.md](mode4.md) for usage and acceptance checks.
