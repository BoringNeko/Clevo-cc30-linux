# EC Mode 4（`121/25 = 0x42`）与 H2RAM 状态回读说明

> 适用项目：**[`clevo-cc-linux`](../README.md)**（已于 COLORFUL P15 23 / Clevo `V25xRNx`、BIOS `1.07.09COLO1`、Linux `7.3.8-arch1-1` 真机实测）。  
> 详细 DSDT/EC 逆向背景与实测数据亦同步记录于 [`docs/hardware-notes.md`](hardware-notes.md#19-ec-mode-4-12125--0x42-and-h2ram-0x6b0x73-readback)。

> [!WARNING]
> **硬件前提、BIOS 前置配置与安全默认**
> - Mode 4 会绕过 EC 固件写死的 `180 W` 整机降功保护（`_Q6C`），**仅限已更换 230 W 及以上电源适配器**的机器使用；180 W 原装电源请勿在 Mode 4 下长期高负载烤机。
> - 单独开启 Mode 4 只绕过 EC 的 `_Q6C` 180 W 降功陷阱；若需完整释放 GPU 140 W 与 230 W+ 整机功耗，需先按 [clevo-ec-mode4-switcher](https://github.com/BoringNeko/clevo-ec-mode4-switcher) 的「第一步：BIOS 隐藏菜单完整调整清单（SREP 解锁）」完成可逆 NVRAM 参数配置（零刷机）。
> - 遵循「安全默认」原则：桌面（KDE/GNOME）`platform_profile = performance` 始终写入普通性能档（`2`）。Mode 4 仅作为显式可选档位出现在控制中心 UI（**`Boost`**）、托盘菜单（**`增强`**）以及 CLI/sysfs（**`mode4`** / `66`）。

---

## 1. 为什么需要 EC Mode 4？

在 COLORFUL P15 23（`i7-12650H + RTX 4060 Laptop`，已在 BIOS 解锁 `TGP/DB Control = FF04`、`Baseline TGP on AC = 1B8` 等功耗墙）上：

1. **EC 8051 的 `180 W` 降功陷阱独立于操作系统运行**：只要处于普通 `performance`（`121/25 = 2`）且整机 `Psys` 连续约 6 秒超过 `180 W`，EC 就会触发 ACPI `_Q6C`（将 `ACBT` 清零并 `Notify(NPCF, 0xC0)`），把 GPU `enforced.power.limit` 从 `140 W` 瞬间打回 VBIOS 默认 `85 W`，直到整机跌破 `130 W`（`_Q6D`）才恢复。
2. **蓝天原生 EC Mode 4（`121/25 = 0x42`，即完整 `ARGS = 0x19000042`）** 在保留性能档 BIOS/CPU/NVPCF `140 W` 功耗表的同时将 EC 切入 Mode 4：完全绕过 `_Q6C`，并在 `fan_mode = auto` 下启用更强的 EC Boost 风扇曲线。

---

## 2. 协议与命名映射

### 2.1 命令 `121/25`（`0x79` / `0x19`）编码语义

| 位域 | 掩码 | 含义 | 说明 |
| :--- | :---: | :--- | :--- |
| `bit 0..5` | `0x3F` | 逻辑模式 `Local2`（`< 4`） | 决定 BIOS/SMM (`PRM0=0x11`)、`CPCM` 与 `NPCF` 档位 |
| **`bit 6`** | **`0x40`** | **EC Mode 4 / Boost 标志** | 绕过 `APPM[Local2]`，直接发 `0xD8 0x01 0x04` 进入 EC Mode 4 |
| `bit 7` | `0x80` | Intel DTT 手动标志（`DTTF`） | **Linux 下保持 `0`** |

| 内部/CLI/sysfs 名称 | UI / 托盘显示 | `121/25` 数值 | `EC_RAM[0x01D9] & 0x0D` | Linux 实测原始字节 | `_Q6C` 180 W 陷阱 |
| :--- | :--- | :---: | :---: | :---: | :--- |
| `quiet` | `quiet` / `静音` | `0` (`0x00`) | `0x08` | `0x88` | 无 |
| `pwrsaving` | `pwrsaving` / `节能` | `1` (`0x01`) | `0x0C` | `0x8C` | 无 |
| `performance` | `performance` / `性能` | `2` (`0x02`) | `0x04` | `0x84`（Win `0x94`） | **触发（降 85 W）** |
| `entertainment` | `entertainment` / `娱乐` | `3` (`0x03`) | `0x00` | `0x80` | 绕过 |
| **`mode4`** | **`Boost` / `增强`** | **`66` (`0x42`)** | **`0x01`** | **`0x81`（Win `0x91`）** | **完全绕过** |

> [!IMPORTANT]
> **切勿发送裸值 `4`（`0x19000004`）**：固件校验 `(value & 0x3F) < 4`，裸值 `4` 会被拒绝；全链路均已拦截 `4`，仅放行 `0..=3` 与 `0x42`（`66`）。

### 2.2 桌面 `platform_profile` 与风扇曲线交互

- **读取映射**：处于 `mode4` 时，内核 `platform_profile` 上报 `performance`（桌面电源页显示「高性能」）。
- **写入映射**：在桌面电源设置点击「高性能」时，内核写入普通 `performance`（`2`），`clevod` 会同步退出 Mode 4 并持久化为 `2`。
- **自定义风扇曲线（实测完全独立）**：Mode 4 与自定义曲线互不覆盖、互不退出——在 `auto` 风扇模式下启用 EC Boost 曲线；切换到 `custom` 后自定义曲线照常生效且 `EC[0x01D9]` 维持 `0x81`。

### 2.3 H2RAM 状态回读（`0x6B` + `0x73`）与唤醒重放

- 内核驱动在启动探测时验证 `_DSM` `0x6B`（设偏移 `0xD9`）+ `0x73`（读 `RH2M` 内存映射 `0xFE0B01D9`，无 `gpe6E` 中断突发），通过后暴露只读节点 `/sys/devices/platform/CLV0001:00/ec_perf_reg`（输出如 `0x81 mode4`）。
- 驱动冷启动尚未收到首次写入前，`perf_mode` 和 `platform_profile` 会自动回退到 H2RAM 回读（按 `byte & 0x0D` 解码，不依赖高半字节），避免 `platform_profile` 冷启动报 `-ENODATA`。
- `clevod` 监听系统总线 `org.freedesktop.login1.Manager::PrepareForSleep`，休眠唤醒约 2 秒后按原顺序重放当前配置，并在开机及唤醒重放 15 秒后通过 `ec_perf_reg` 复查 EC 状态（已一致则跳过写入，若被固件/EC 漂移则自动补切；期间若用户手动切换模式则取消复查）。

---

## 3. 使用与验收命令

```bash
# 1. 查看支持模式与通过 D-Bus 切换 Mode 4（去掉 --apply 可先干跑预览）
clevo-cc --transport dbus profile list
clevo-cc --transport dbus profile set 66 --apply

# 2. 核验 sysfs、H2RAM 真实 EC 寄存器、持久化配置与桌面 platform_profile
cat /sys/devices/platform/CLV0001:00/perf_mode          # 预期: mode4
cat /sys/devices/platform/CLV0001:00/ec_perf_reg        # 预期: 0x81 mode4
grep perf_mode /etc/clevo-cc/clevod.toml                # 预期: perf_mode = 66
cat /sys/class/platform-profile/platform-profile-0/profile  # 预期: performance

# 3. 诊断输出 EC 当前 Mode 4 状态
clevo-cc --transport dbus doctor | grep -E "ec_perf_reg|perf_mode"
```

### 2026-12-12 真机实测与全链路验收摘要（COLORFUL P15 23 / `1.07.09COLO1` / `7.3.8-arch1-1`）

- **H2RAM 读回与切换**：`0x84`（`& 0x0D == 0x04`）→ 下发 `0x19000042` 返回 `0x79` → `0x81`（`& 0x0D == 0x01`）→ 恢复 `2` 回到 `0x84`。
- **230 W 双烤对照**：`0x84` 整机超 180 W 约 6 秒后触发 `_Q6C`，`enforced.power.limit` 跌回 `85.0 W` 锁死；`0x81` 下整机持续 **250 W**（CPU ~73 W + GPU ~140 W），`enforced.power.limit` 稳定维持 `140.0 W`，GPU ~80–81 °C。
- **风扇曲线独立性**：先 `custom` 后切 `0x42` 不改写命令 13 曲线也不退出 `custom`；Mode 4 下切换 `auto`（启用 EC Boost 曲线）与 `custom` 均保持 `0x81`。
- **插拔电源**：拔电后再插回 230 W 电源，`EC[0x01D9]` 维持 `0x81`。
- **驱动 / daemon / CLI / `doctor`**：`clevo-cc` 启动探针识别 `EC H2RAM perf register available (0x81 -> mode4)` 且不再出现 `platform_profile: Failed to get profile` 报错；`profile set 66 --apply`、持久化 `perf_mode = 66` 与 `doctor`（`driver.ec_perf_reg: raw=0x81 mask=0x01 (mode4, EC Mode 4 active)`）全部通过。
- **UI / 托盘与 KDE 联动**：Electron 控制中心整行 **`Boost`** 按钮（含 230 W 提示）及托盘 **`增强`** 高亮正常；KDE 电源滑块切「高性能」正确退出 Mode 4 回到 `performance`（`0x84`）。
- **冷重启与休眠唤醒重放**：关机冷重启后 `clevod` 自动恢复 `mode4`（`0x81`）并在 15 s 后 `delayed perf_mode recheck confirmed EC state mode=66`；`systemctl suspend` 唤醒触发 `PrepareForSleep(false)` 2 s 重放与 15 s 延迟 H2RAM 复检确认 `mode=66`，`perf_mode` 与 `ec_perf_reg` 保持 `mode4` / `0x81 mode4`。
