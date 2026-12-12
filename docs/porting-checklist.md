# 新机型 DSDT 校对指南（C 级机型移植 Checklist）

本文供**未列入 A 级验证列表**的蓝天（Clevo）模具用户使用（如其他品牌 OEM 的 Clevo 公模：
七彩虹、神舟、机械革命、System76、TUXEDO、Schenker/XMG 等）。按本文步骤即可在不阅读源码、
不修改固件的前提下，独立判断目标机型是否兼容 `clevo-cc-linux`，并产出可供维护者合入支持矩阵的证据。

> **核心安全原则**：
> 1. **先只读，后试写**：第 0–2 步与第 3.1 步全部是只读操作，不会改写 EC 或 BIOS。
> 2. **绝不直接裸写 EC（`ec_sys`）**：所有受控测试均经内核驱动或 `clevod`（PolicyKit）完成。
> 3. **高风险功能后置**：显卡切换（MUX，`PK04/0x16`）和 EC Mode 4（`121/25 = 0x42`）在基础风扇/温度验证通过前**不要**启用。

参考基准机型：**COLORFUL P15 23**（Clevo `V25xRNx`，BIOS `1.07.04COLO2` / `1.07.09COLO1`）。
全部底层逆向证据见 [hardware-notes.md](hardware-notes.md)。

---

## 第 0 步：记录本机 DMI 与环境信息（只读）

运行以下命令保存机型三元组、BIOS 版本与内核版本：

```bash
grep . /sys/class/dmi/id/{sys_vendor,product_name,board_name,bios_version} 2>/dev/null
uname -r
ls -la /sys/bus/acpi/devices/ | grep -i clv || echo "(no CLV* ACPI device)"
```

如果已经编译或安装了 CLI，也可以直接跑一次只读诊断：

```bash
clevo-cc --transport driver doctor
```

观察 `dmi.support_tier` 与 `acpi.device`：
- 若 `CLV0001:00` 不存在，该机型可能不是 DCHU 架构（例如老款 WMI `WMBB` 模具），本驱动无法直接绑定。
- 若 `CLV0001:00` 存在且 `dmi.support_tier` 提示 `tier=C (unverified model)`，继续下面的 DSDT 校对。

---

## 第 1 步：导出并反编译 ACPI 表（只读）

先安装 `acpica` 工具包（包含 `acpidump` 与 `iasl`）：

| 发行版 | 安装命令 |
|---|---|
| Arch / CachyOS | `sudo pacman -S --needed acpica` |
| Debian / Ubuntu | `sudo apt install acpica-tools` |
| Fedora / RHEL | `sudo dnf install acpica-tools` |
| openSUSE | `sudo zypper install acpica` |

在仓库根目录执行只读导出脚本（输出目录 `acpi-verify/` 已加入 `.gitignore`）：

```bash
./scripts/verify-acpi.sh acpi-verify
```

脚本会导出二进制表、反编译成 `.dsl` 文件，并自动检索 `CLV0001`/`CLV0002` 以及 DCHU `_DSM` GUID。

---

## 第 2 步：DSDT 逐项校对表（纯静态检查）

在 `acpi-verify/*.dsl`（通常在 `dsdt.dsl` 或某个 `ssdt*.dsl` 中）逐项核对以下内容，并记录所在文件与行号。

### 2.1 必检项（决定驱动能否安全加载与基础读写）

| # | 校对项 | 检索关键字 | 基准机型（P15 23）预期 | 不符时的含义 |
|---|---|---|---|---|
| **M1** | DCHU 设备与 `_STA` | `CLV0001` | `Device (DCHU) { Name (_HID, "CLV0001") ... }`，且 `_STA` 返回 `0x0F`（15） | 若只有 `CLV0002` 或无 `_HID`，需先确认设备名；若 `_STA != 0x0F`，驱动无法绑定 |
| **M2** | `_DSM` GUID 与参数形态 | `93f224e4-fbdc-4bbf-add6-db71bdc0afad` | `Method (_DSM, 4, Serialized)` 校验该 UUID；`Arg2` 为命令号，`Arg3` 为 `Package`（`DerefOf (Arg3 [Zero])` 或经 helper 拆包） | GUID 不同则属于另一套协议；`Arg3` 非 `Package` 则驱动的 `_DSM` 封装需调整 |
| **M3** | 核心命令分派表 | `PK0C`、`PK0D`、`PK0E`、`GCMD`、`SCMD` | `_DSM` `Switch (Arg2)` 分派：`12→PK0C`、`13→PK0D`、`14→PK0E`、`4→PK04`、`121/122/96/16/60/82→GCMD/SCMD` | 缺少某分支则对应功能会返回 `0x80000002`（`-EOPNOTSUPP`） |
| **M4** | 命令 12（`PK0C`）风扇状态偏移 | `Method (PK0C` | 返回缓冲 ≥ 22 字节：`[2..3]`=`RPM1`、`[4..5]`=`RPM2`、`[6..7]`=`RPM3`（大端周期，`2156250 / period`）；`[0x10..0x15]` 为温度字段（`[0x12]`/`[0x13]` 经硬件验证为 CPU/GPU1） | 偏移不同会导致 RPM 或温度读数错乱，**不可直接套用** |
| **M5** | 命令 13/14（`PK0D`/`PK0E`）曲线布局 | `Method (PK0D`、`Method (PK0E` | `PK0D`：`[0x0C]`=`FANQ`、`[0x0F]`=`KBTP`、`[0x10..0x27]` 为 `F1..F3` 四点（`T1,D1..T4,D4`）。`PK0E`：仅写入中间两点 `[0x02..0x0D]` 及斜率 `[0x0E..0x1D]`，成功返回 `0x14`（20） | **极关键**：若 `PK0E` 偏移或成功码不同，写入风扇曲线会写错寄存器或报 `-EIO` |
| **M6** | 命令 121 子命令（风扇/性能模式） | `SCMD` / `0x79` / `0xD7` / `0xD8` | `sub=1` 写风扇模式（`0`=auto、`1`=max、`5`=maxq、`6`=custom、`8`=quiet）；`sub=25`（`0x19`）写性能模式（`0..3`，受 `PSF4 & 0x04` 门控） | 枚举映射或位掩码不同会导致模式错位；先确认 `sub=1` 与 `sub=25` 的 `Switch` 分支 |

快速检索命令示例（在 `acpi-verify/` 内运行）：

```bash
grep -n -C 5 "Method (PK0C\|Method (PK0D\|Method (PK0E\|Method (PK04" ./*.dsl
grep -n -C 4 "RPM1\|FANQ\|KBTP\|F1T1\|F1T2" ./*.dsl
```

### 2.2 可选扩展项（按硬件能力自动探测或按需核对）

| # | 扩展功能 | 静态/运行时检查方式 | 预期行为与注意事项 |
|---|---|---|---|
| **O1** | 低中断 EC 转速直读（`fan_periods`） | 搜索 `PNP0C09`（EC 设备）下是否存在 `RPM1` / `RPM2` 字段 | 驱动在 `probe` 时自动查找并与命令 12 交叉核验，一致才启用 2 s 直读；不一致自动回退，无风险 |
| **O2** | 键盘 RGB（RGB15 vs ITE HID） | 运行 `lsusb \| grep -i 048d`；核对 `PK0D` 的 `KBTP`（`kb_type`）与命令 `103` 分支 | `048d:8910` 走用户态 USB HID；`kb_type=6/22` 走内核 `keyboard_rgb`（命令 103）。停 daemon 后可用 `probe 0..2` 判别单区还是三区（见 `kernel/clevo-cc/README.md`） |
| **O3** | 电池充电阈值（标准 vs FlexiCharger） | 先查 `/sys/class/power_supply/BAT*/charge_control_*`；再查 DSDT `PK04` 是否含子命令 `30`（`0x1E`）与 `31`（`0x1F`） | 驱动会自动探测 `PK04` 30/31 并校验返回数组；`doctor` 的 `power.flexicharger` 会核对 ACPI 电池路径绑定 |
| **O4** | 显卡模式切换（MUX） | 查 DSDT `PK04` 子命令 `0x08`（特征表）、`0x15`（读状态）、`0x16`（写目标） | 驱动对未知机型默认**只读暴露 `mux_status`**；必须显式加模块参数 `clevo_cc.force_mux=1` 才暴露 `mux_mode`。**测试前务必确认进 BIOS 恢复混合模式的方法**（见 [desktop-ui.md](desktop-ui.md#显卡模式mux)） |
| **O5** | EC Mode 4（`0x42`）与 H2RAM 状态回读 | 查 `121/25` 中 `bit 6`（`0x40`）是否走 Mode 4 分支；查命令 `0x6B`/`0x73` 是否读写 `RH2M`（`EC_RAM[0x01D9]`） | 驱动仅在 `0x6B`/`0x73` 回读解码合理时暴露 `ec_perf_reg`；**原装 ≤ 180 W 电源严禁长时间开启 Mode 4 满载**（见 [mode4.md](mode4.md)） |

---

## 第 3 步：只读真机试跑与受控可逆验证

完成第 2 步且 **M1–M6 均吻合**后，再进行实机验证。

### 3.1 只读试跑（不改写任何固件状态）

1. 编译内核驱动与 Rust 工具（详见 [install.md](install.md)）：

   ```bash
   make -C kernel/clevo-cc
   cargo build --release -p clevod -p clevo-cc-cli
   ```

2. 临时加载驱动（不安装到系统，重启即失效）：

   ```bash
   sudo insmod kernel/clevo-cc/clevo-cc.ko
   journalctl -k -n 40 --no-pager | grep -i clevo
   ```

3. 运行只读硬件检查与冒烟脚本（不会写入任何硬件状态）：

   ```bash
   ./target/release/clevo-cc --transport driver doctor
   ./scripts/smoke-hardware.sh --bin ./target/release/clevo-cc
   ```

4. 人工核对以下读数是否与现实一致：
   - `cat /sys/devices/platform/CLV0001:00/hwmon/hwmon*/fan*_input` 与 `sensors` 或实际风扇听感一致（空转或轻载转速合理，无 65535/乱码）。
   - `cat /sys/devices/platform/CLV0001:00/fan_curve` 输出合法 `fan_count`、`kb_type` 与单调递增的四点温度。
   - `cat /sys/devices/platform/CLV0001:00/capabilities` 返回 5 行 32 位十六进制值，无报错。
   - `dmesg` 无 `BUG` / `Oops` / ACPI 异常。

### 3.2 分步可逆写入验证（全部通过再安装常驻服务）

确认 3.1 只读完全正常后，建议按以下顺序从低风险到高风险逐项验证（每步均可逆）：

1. **风扇模式**：先切 `max` 听风扇起速，再切回 `auto` 确认回落（`clevo-cc --transport driver fan-mode set ... --apply` 或经 `clevod` D-Bus）。
2. **自定义风扇曲线**：记录原始 `fan_curve` 后只微调 `T2/D2`、`T3/D3`，读回确认仅中间两点变化、再恢复原值；或跑 `scripts/curve-test.sh`。
3. **性能模式与 `platform_profile`**：切换 `quiet` / `balanced` / `performance`，观察桌面电源滑块是否同步联动。
4. **键盘 RGB**（如有）：设置静态红色与亮度，再恢复原色或 `mode off`；RGB15 机型停 daemon 后可按 `kernel/clevo-cc/README.md` 用 `probe 0..2` 确认单区/多区。
5. **充电阈值**（如有）：优先经 `clevod` D-Bus 预览并 `--apply` 一个固件允许窗口，读回核对，验证后再恢复默认。
6. **显卡 MUX（最后再测，高风险）**：仅在 `mux_status` 返回合理值（如 `3 6 0`）且已确认本机 BIOS 快捷键/恢复路径后，临时以 `sudo insmod kernel/clevo-cc/clevo-cc.ko force_mux=1` 测试一次重启双向切换（混合 → 独显 → 混合）。

测试完毕如暂不常驻安装，直接卸载模块即可还原：

```bash
sudo rmmod clevo_cc
```

---

## 第 4 步：提交兼容性报告（从 C 级升至 A 级）

如果你完成了上述验证并希望将该机型加入项目的 A 级支持矩阵与驱动白名单，请在 Issue 或 PR 中附上下列信息：

### 兼容性报告模板

```markdown
### 机型信息
- `sys_vendor`:
- `product_name`:
- `board_name`:
- `bios_version`:
- Clevo 模具型号（如有）:
- 发行版与内核版本（`uname -r`）:

### DSDT 校对结果（第 2 步）
- [ ] M1 `CLV0001` 存在且 `_STA = 0x0F`
- [ ] M2 `_DSM` GUID `93f224e4-fbdc-4bbf-add6-db71bdc0afad` 与 `Package` 参数一致
- [ ] M3 命令分派表（`PK0C`/`PK0D`/`PK0E`/`PK04`/`GCMD`/`SCMD`）一致
- [ ] M4 `PK0C` 转速/温度偏移一致
- [ ] M5 `PK0D`/`PK0E` 曲线偏移与成功码 `0x14` 一致
- [ ] M6 `121/1` 与 `121/25` 子命令映射一致

### 功能实测结果（第 3 步）
- 风扇转速 / `fan_periods` 低中断直读：通过 / 未测 / 不支持（说明）
- 风扇模式与自定义曲线读写：通过 / 未测 / 不支持
- 性能模式与 `platform_profile`：通过 / 未测 / 不支持
- EC Mode 4 与 `ec_perf_reg`：通过 / 未测 / 不支持
- 键盘 RGB（说明 `kb_type` 与单区/多区/ITE HID）：通过 / 未测 / 不支持
- 电池充电阈值（标准 / 原生 FlexiCharger）：通过 / 未测 / 不支持
- 显卡 MUX（`mux_status` 输出、是否验证 `force_mux=1` 双向重启）：通过 / 未测 / 不支持

### 诊断附件（请脱敏后粘贴）
- `clevo-cc --transport dbus doctor --json`（或 `--transport driver doctor --json`）输出
- `cat /sys/devices/platform/CLV0001:00/{capabilities,fan_curve}` 与 `dmesg | grep -i clevo`
```

### 合入 A 级机型时维护者需同步更新的位置

当某款新机型完整通过真机验收后，项目只需同步更新以下三处（不散落硬编码）：

1. [docs/support-matrix.md](support-matrix.md)：在支持等级与功能验证表中登记该机型与已验收 BIOS 版本；
2. [crates/clevo-cc-cli/src/doctor.rs](../crates/clevo-cc-cli/src/doctor.rs)：在 `VERIFIED_TIER_A_MODELS` 追加 DMI 三元组与验证范围；
3. [kernel/clevo-cc/clevo-cc.c](../kernel/clevo-cc/clevo-cc.c)：若已完成 MUX 双向重启真机验收，在 `clevo_cc_mux_write_dmi` 追加 DMI 匹配项以默认放行 `mux_mode`。
