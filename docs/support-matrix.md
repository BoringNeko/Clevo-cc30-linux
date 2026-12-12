# 支持矩阵与发行版适配

本文说明 `clevo-cc-linux` 在哪些系统上可运行、依赖什么、以及不同发行版/桌面
需要额外做什么。结论先行：**用户态（clevod/CLI/UI）跨发行版；内核驱动跨内核
但只保证本机型；PolicyKit 认证代理由桌面决定，不是项目依赖。**

## 1. 组件与可移植性

| 组件 | 依赖 | 跨发行版？ |
|---|---|---|
| `clevo-proto` | 无（纯 Rust，零依赖） | ✅ 任意平台，可 `cargo test` |
| `clevo-transport` | Mock 无依赖；`acpi_call`/driver 需 Linux | ✅ 任意 Linux |
| `clevo-cc-cli` | D-Bus（zbus） | ✅ 任何有 D-Bus 的 Linux |
| `clevod` | systemd + D-Bus + polkit | ✅ 任何有 systemd/polkit 的 Linux |
| `ui/`（Tauri 2） | webkit2gtk-4.1、gtk3、libsoup3 | ✅ 主流发行版 |
| `ui/electron`（Electron） | Node + pnpm（运行时自带 Chromium） | ✅ 任意 Linux |
| `kernel/clevo-cc` | Linux 内核 ACPI 子系统 | ✅ 跨内核可编；**协议只保证 P15 23** |

## 2. 支持等级

| 等级 | 含义 |
|---|---|
| **A · 已验证** | 真机跑通并出文档：本机 COLORFUL P15 23 + CachyOS（Arch 系） |
| **B · 应当可用** | 依赖都是通用的，理论上可用，未真机验证（其他 Arch/Debian/Fedora 等） |
| **C · 需移植** | 不同机型/模具的 `_DSM` 协议不同，需重新按 DSDT 校对 |

**机型**：目前唯一 A 级机型是 **COLORFUL P15 23**（Clevo `V25xRNx` 模具，INSYDE BIOS `1.07.04COLO2` / `1.07.09COLO1`）。
其他同代 Clevo 机型大概率可用，但命令号/曲线偏移/能力位必须以本机 DSDT 为准——运行
`clevo-cc --transport driver doctor` 可通过 `dmi.support_tier` 查看当前机型的支持等级提示，
未知机型请按 [porting-checklist.md](porting-checklist.md) 逐步只读核对并提交兼容性报告
（底层偏移参考见 [hardware-notes.md](hardware-notes.md)）。

### 2.1 功能验证状态（COLORFUL P15 23）

以下区分真机验证、离线测试和待验收项目；详细证据与偏移见
[hardware-notes.md](hardware-notes.md)。

| 功能 | 状态 | 验证方式 |
|---|---|---|
| 风扇转速（CPU / GPU1） | ✅ 已验证 | 与 `sensors` 的 `fan1`/`fan2` 逐字吻合 |
| 低中断风扇轮询（`v0.2.3`+） | ✅ 本机回归通过 | `1.07.04COLO2` 两轮各 60 秒 `gpe6E` 增量为 0 和 12，单秒峰值 0 和 2，轻负载 GPU RPM 自动更新至约 2000–3000；`1.07.09COLO1`（`7.3.7-arch1-1`）通过 `PNP0C09` 通用探测 + 启动时命令 12 交叉核验（`1344,0,0`），`clevod` 自动启用 2 s 直读且 `gpe6E` 平稳无突发 |
| CPU / GPU 温度 | ✅ 已验证 | 负载时与 `sensors` 一致（87 = 87 °C） |
| 风扇曲线**读取** | ✅ 已验证 | 与出厂值一致 |
| 风扇曲线**写入** | ✅ 已验证 | 写入后读回 EC，只改中间两点；10 轮压测全过（`scripts/curve-test.sh`） |
| 曲线**经 daemon 写入**（含读回原样写回） | ✅ 已验证 | 端到端往返测试 + 真机写入（`curve_round_trips_through_the_daemon`） |
| **GPU1 曲线生效** | ✅ 已验证 | 改 GPU1 曲线后转速随之变化 |
| 风扇模式（auto/quiet/max/maxq/customize） | ✅ 已验证 | 转速随之变化，可逆 |
| 性能模式（0–3） | ✅ 已验证 | 四种模式均被固件接受 |
| EC Mode 4（`mode4` / `0x42` / Boost）与 H2RAM 状态回读 | ✅ 全链路真机验收通过 | BIOS `1.07.09COLO1`（`7.3.8-arch1-1`，230 W 电源）已验收：`ec_perf_reg` 探针与冷启动回退（消除 `platform_profile` 冷启动报错）、250 W 双烤绕过 `_Q6C` 180 W 降功、与自定义风扇曲线独立共存、D-Bus/CLI/`doctor`、UI `Boost` / 托盘 `增强` 及 KDE「高性能」退出回 `0x84`、冷重启自恢复与 `PrepareForSleep` 休眠唤醒重放 + 15 s 延迟 H2RAM 复检确认 `mode=66`。[详见 mode4.md](mode4.md) |
| 显卡模式（MUX） | ✅ 全链路真机验收通过 | BIOS `1.07.04COLO2`（支持位图 `0x06`）双向重启切换已验证；BIOS `1.07.09COLO1`（`7.3.7-arch1-1` / `7.3.8-arch1-1`）已通过通用 `PK04` `0x08`/`0x15` 协议探测（`mux_status` 读回 `3 6 0`）、`mux_mode` 机型表放行、混合模式 DP 外接输出直连 dGPU（`card1-DP-1` on `0x10de`、`card2-eDP-2` on `0x8086`）以及拔除外接屏后 NVIDIA Runtime D3 `suspended` 验收；CLI `mux status/set`、PolicyKit 审计、`mux_pending` 开机核验与 `doctor` 均已接入。其他未验证蓝天机型探测通过后默认暴露只读 `mux_status`，传 `force_mux=1` 解锁写入。[真机记录](hardware-notes.md#18-graphics-mux) |
| PolicyKit 授权（含拒绝路径） | ✅ 已验证 | 无代理时正确拒绝，不误放行 |
| **跨重启持久化**（风扇/性能模式 + 曲线） | ✅ 已验证 | 关机重启后 daemon 重放，EC 从出厂值被改写为保存值；`perf_mode` 同样恢复 |
| **出厂曲线快照** | ✅ 已验证 | 冷启动捕获值与本机原始出厂值逐点一致（含 gpu2 的 0,1%/0,2%）；热重启正确判为"未知"不误捕获 |
| 安装器：旧模块重载 / 陈旧构建重建 / 运行中 UI 替换 | ✅ 已验证 | 真机 `install.sh` + `scripts/tests-install-*.sh` |
| 内核稳定性（写入路径） | ✅ 已验证 | 无 `BUG`/`Oops`/`usercopy_abort` |
| 键盘 RGB | ✅ 已验证，单区 RGB | 本机 `kb_type=6` 通过内核 `keyboard_rgb` 节点走命令 103；整块键盘共用一个 RGB 通道，静态红色已实测保持 35 秒不熄灭，EC 有效亮度范围确认是 `0..191`。无该节点时明确显示不可写，`048d:8910` 设备使用 USB HID |
| 电池状态 | 真机读取已验证 | BAT0 容量、状态、健康度、循环次数及外接电源可读；缺失字段显示未知 |
| 标准充电阈值 | 已实现；本机无标准接口 | 本机使用下列原生通道；提供标准 start/end threshold 的其他机型需单独真机验收 |
| 原生 FlexiCharger | ✅ 读写、窗口对照、关闭恢复与重启重放已验证 | 接电 93% 时 80–90% 停充 / 95–100% 充电；2026-12-13 已验证 `80–90% enabled=1` 跨重启重放无报错及 `--enabled false` 立即恢复充电（`0 → 897000 µA`）；固定窗口自然充停周期因电池老化待健康电池验收，失败恢复已离线验证 |
| 桌面电源模式 | ✅ KDE 双向联动已验证；GNOME 待验收 | 2026-11-25，KDE 切节能后控制中心自动跟随，控制中心切均衡后 KDE 自动跟随；内核与持久化值一致。见 `power.md` |
| 热键 / 宏集成 / XDG OSD | ✅ 已实现并完成离线与 D-Bus 集成测试 | 主页侧边栏「热键」页支持 UI 内点击录制实体组合键与热重载全局只读 `evdev` 监听（Tauri/Electron 双壳通用，默认键位同步 Windows `Fn+1/3/Esc/*/+/-`）；CLI `clevo-cc hotkey` 同步支持 `trigger`（对接 KDE/GNOME/`keyd`/`kanata`）与 `watch`；全部写动作经 `clevod` + PolicyKit 且 `cycle-perf` 永不自动切入 Mode 4；XDG `org.freedesktop.Notifications` 原地刷新 OSD 与无桌面优雅降级已通过测试。见 [hotkeys.md](hotkeys.md) |
| 超频 | ❌ 不在二期范围 | 不提供频率或电压写入 |

> 写入相关的语义细节（整表替换、read-modify-write、成功码 `0x14`）见
> `hardware-notes.md` §7.2；**写入实际存了什么**（只写中间两点、duty 单位、
> 部分通道）见 §7.4；sysfs 文本格式的读写差异见 §13.4；温度换算与偏移见 §10.4。

电池阈值的完整充电周期、重启恢复及 KDE 状态差异见 [power.md](power.md)。
桌面 UI 与仅驻留托盘的登录自启动见 [desktop-ui.md](desktop-ui.md) 和
[autostart.md](autostart.md)；安装排障先运行 `clevo-cc --transport dbus doctor`。

## 3. 系统依赖（按发行版）

### 3.1 用户态（clevod / CLI）

| 发行版 | 安装命令 |
|---|---|
| Arch / CachyOS | `sudo pacman -S --needed dbus polkit systemd-libs` |
| Debian / Ubuntu | `sudo apt install dbus polkitd libudev1` |
| Fedora / RHEL | `sudo dnf install dbus polkit` |
| openSUSE | `sudo zypper install dbus-1 polkit` |

### 3.2 内核驱动构建

需要目标内核的 headers/build 目录：

| 发行版 | 包 |
|---|---|
| Arch / CachyOS | `linux-headers`（或对应内核的 headers） |
| Debian / Ubuntu | `linux-headers-$(uname -r)` |
| Fedora | `kernel-devel` |
| openSUSE | `kernel-devel` |

本机内核用 **Clang + ThinLTO** 构建，因此编译需 `LLVM=1`：

```bash
make -C /usr/lib/modules/$(uname -r)/build M=$PWD LLVM=1
```

> 普通 GCC 内核无需 `LLVM=1`。`kernel/clevo-cc/Makefile` 会读目标内核的
> `CONFIG_CC_IS_CLANG` 自动选择，也可显式 `make LLVM=1` 覆盖（见 `install.md` §2）。

### 3.3 UI（Tauri 2）

`scripts/setup-ui-env.sh` 会检测并按发行版打印命令；手动安装：

| 发行版 | 包 |
|---|---|
| Arch / CachyOS | `webkit2gtk-4.1 gtk3 libsoup3 base-devel libayatana-appindicator` |
| Debian / Ubuntu | `libwebkit2gtk-4.1-dev libgtk-3-dev libsoup-3.0-dev libayatana-appindicator3-dev build-essential` |
| Fedora | `webkit2gtk4.1-devel gtk3-devel libsoup3-devel libayatana-appindicator-gtk3-devel` |

> 托盘图标在 Linux 上依赖 `libappindicator3` / `libayatana-appindicator3`；
> 缺省桌面环境（KDE/GNOME）都带 StatusNotifier 宿主，安装该库后托盘即可显示。
>
> Linux 的托盘是 AppIndicator，**只支持原生菜单、不向程序发送点击事件**（与
> Windows/macOS 不同），因此托盘菜单直接包含全部功能：
> - **性能模式** 子菜单（静音 / 节能 / 性能 / 娱乐 / 增强），当前模式用条目前的 **`▶`**
>   标出、其余用 **`・`**（两者字形宽度相同，因此对齐；用空格填充不行——渲染器
>   会裁掉行首空格，且空格与可见字形不等宽），切换经 daemon 的 PolicyKit
>   授权，无需打开窗口；
> - **打开控制中心**、**退出**。
>
> 模式标记放在**条目**上而不是子菜单标题上：AppIndicator 的菜单经
> `com.canonical.dbusmenu` 由宿主（plasma 的 `gmenudbusmenuproxy`）渲染，
> `Submenu::set_text` 只改 GTK 标签，宿主不会可靠刷新，标题会停在旧值。切换后
> 重建整个菜单并 `TrayIcon::set_menu` 重新挂载，宿主才会重读结构。
>
> **关闭窗口 = 回到托盘**：点标题栏的关闭按钮（或窗口管理器自己的关闭）不会
> 退出程序，托盘的功能继续可用（`lib.rs` 拦截 `CloseRequested` 并
> `prevent_exit`）。要真正退出，用托盘的 **退出**，或设置 → **应用程序** → **退出**。

### 3.4 UI（Electron）

Electron 壳自带 Chromium，**不依赖 webkit2gtk**，因此更适合 WebKitGTK 有问题的
环境（尤其 NVIDIA 专有驱动，见 `hardware-notes.md` §15）。构建/运行需要：

| 发行版 | 包 |
|---|---|
| 通用 | Node ≥ 18 + pnpm；首次构建会下载 Electron 运行时 |

运行时依赖由 Electron 自带，通常无需额外系统库；托盘同样依赖
`libappindicator3` / `libayatana-appindicator3`。安装与行为细节见
[`electron.md`](electron.md)。

> **关闭窗口 = 销毁窗口、回到托盘**（与 Tauri 的"隐藏"不同）：Electron 下会调用
> `destroy()` 释放 Chromium 渲染进程（实测省约 600 MB 常驻内存），托盘保留，
> 重开时重建窗口；后端 `--serve` 不重启（`electron.md` §6）。

## 4. PolicyKit 认证代理（由桌面决定）

`clevod` **只调用标准 PolicyKit**（`org.freedesktop.PolicyKit1.Authority`），
不绑定任何具体认证代理。是否弹窗、如何弹窗由用户当前桌面的代理负责。
**没有代理时不会误放行**：交互检查会等待，`clevod` 加了 60s 超时，超时按
"授权不可用"处理并回退为仅 root（见 `hardware-notes.md` §14）。

**支持范围：KDE Plasma 与 GNOME。** 其他桌面（Hyprland/Sway/MATE/XFCE/LXQt
等）不在支持范围内，可能可以工作但未经验证。

| 桌面 | polkit 认证代理 | 状态 |
|---|---|---|
| KDE Plasma | `polkit-kde-agent` | 支持 |
| GNOME | `polkit-gnome` 或桌面内建 | 支持 |
| 无桌面 / headless | —— | 用 root 运行，或安装放行规则 |
| 其他桌面 | —— | 不在支持范围 |

> 代理属于桌面环境，不在项目打包范围内。`clevod` 只调用标准 PolicyKit，
> 弹窗由上述受支持桌面的代理负责；认证后是否跨调用缓存由代理决定。

## 5. 已知的发行版相关注意点

1. **内核编译器的 LTO**：Clang+ThinLTO 内核需 `LLVM=1`（Arch/CachyOS 常见）。
2. **udev 规则编号**：若给设备加 ACL，规则号须 < 73（`73-seat-late` 之前）。
3. **`libayatana-appindicator` 的 pkg-config 名**：Arch 上是
   `ayatana-appindicator3-0.1`，不是 `libayatana-...`。
4. **NVIDIA + WebKitGTK 的 `Gdk Error 71`**：NVIDIA 专有驱动（实测 610.57.04）
   下 WebKitGTK 2.52 分配 GBM 缓冲失败，窗口映射前即崩溃，**与合成器无关**
   （KDE/GNOME/wlroots、Wayland/X11 均重现）。UI 与 `scripts/run-ui.sh` 默认设置
   `WEBKIT_DMABUF_RENDERER_FORCE_SHM=1`：只把 DMA-BUF 传输改为共享内存，保留
   GL 合成器，因此硬件加速与毛玻璃模糊都仍然可用。**不要**用
   `WEBKIT_DISABLE_DMABUF_RENDERER=1` 作为首选——它会彻底关闭加速合成器，
   导致模糊失效、CPU 占用升高；它仅作为"软件渲染"兜底开关保留。
5. **NVIDIA + WebKitGTK 的退出崩溃（coredump）**：同一驱动栈（实测 615.71.09 +
   WebKitGTK 2.52.6）在**退出时**也会崩：web 进程在 `do_exit` 里跑 EGL 析构
   （TLS destructor 里的 `eglTerminate`）时踩到 `libnvidia-eglcore` /
   `libnvidia-glsi`，`SIGSEGV`，每次关窗留下 50–90 MB 的 coredump 并弹 DrKonqi。
   它与 `Gdk Error 71` 是两回事，**加 `FORCE_SHM` 也一样崩**；父进程侧无法规避
   （等子进程退完反而更容易崩）。
   **修复**：UI 启动时设 `WEBKIT_SKIA_ENABLE_CPU_RENDERING=1`（`prefs.rs`），
   让 web 进程不做 GPU 光栅，那条析构路径就不会被建立。实测 8/8 无 coredump
   （修复前 8/8 崩）；加速合成器保留，毛玻璃不受影响（与默认设置的截图差异
   2.0% RMSE，而 `WEBKIT_DISABLE_DMABUF_RENDERER` 是 4.6%，模糊肉眼可见丢失）。
   用 `scripts/check-webview-teardown.sh` 守护：启动 app、关窗、等子进程退出，
   有存活子进程或 coredump 即失败。分析见 `hardware-notes.md` §15.4。
6. **托盘是 AppIndicator（仅菜单）**：Linux 的托盘不支持自绘弹窗，也**不向程序
   发送点击事件**（只有 Windows/macOS 会），因此托盘功能全部放在原生菜单里
   （性能模式子菜单 + 打开控制中心 + 退出）。需要 `libappindicator3` /
   `libayatana-appindicator3` 与桌面的 StatusNotifier 宿主（KDE/GNOME 自带）。
7. **systemd 是默认假设**：`clevod` 的打包文件是 systemd unit；
   非 systemd 发行版需自行写服务脚本（代码本身不依赖 systemd）。

## 6. 分发与安装（S9，已完成）

- [x] **DKMS 打包**：`kernel/clevo-cc/dkms.conf` + 自动 Clang 检测，内核升级后自动重编。
- [x] **通用安装/卸载**：`packaging/install.sh` / `uninstall.sh`（发行版无关，可回滚、
      支持 `--dry-run`/`--purge`）。
- [x] **Arch/CachyOS**：`packaging/arch/PKGBUILD` + `clevo-cc-linux.install`。
- [x] **Debian/Ubuntu**：`packaging/debian/`（debhelper + `dh-sequence-dkms`，拆三个子包）。
- [x] **Fedora/openSUSE**：`packaging/rpm/clevo-cc-linux.spec`（`packaging/build-packages.sh rpm`）。
- [x] **udev 规则**：`packaging/udev/99-clevo-cc.rules`（`clevo-cc` 组，可选）。
- [x] **文档**：`docs/install.md`（安装/升级/卸载/排障）。
- [x] **其他机型（C 级）DSDT 校对流程**：[porting-checklist.md](porting-checklist.md)（配合 `scripts/verify-acpi.sh` 与 `doctor` 的 `dmi.support_tier` 提示）。
