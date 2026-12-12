# 热键、宏集成与桌面 OSD（WP4）

本文说明如何在 Linux 桌面上为 `clevo-cc-linux` 配置快捷键、复用 `keyd` / `kanata` 宏引擎，以及使用基于 XDG 标准的桌面 OSD 提示。

## 1. 设计边界与安全原则

- **不复刻 Windows 键盘过滤驱动**：不拦截、不抢占键盘（evdev 监听绝不调用 `EVIOCGRAB`）；宏与底层改键直接复用成熟的 `keyd` 或 `kanata`。
- **绝不阻塞硬件轮询**：热键动作运行在用户会话侧（`clevo-cc hotkey`），通过独立 D-Bus 客户端调用 `clevod`，完全不参与 `clevod` 的风扇/EC 轮询循环；`hotkey watch` 采用独立读线程 + 有界队列非阻塞分发，即使正在等待 PolicyKit 弹窗也绝不卡顿键盘输入。
- **写操作单点 + PolicyKit + 默认干跑**：所有硬件写入都经 `clevod` 与 PolicyKit 校验，未加 `--apply` 时默认 dry-run。
- **性能循环安全底线**：`cycle-perf` 只在固件支持的标准模式（`quiet` → `pwrsaving` → `entertainment` → `performance`）间循环，**绝不自动切入 EC Mode 4（`0x42`）**；若当前处于 Mode 4，按 `cycle-perf` 会安全退回标准档位。
- **原生 XDG OSD 与无桌面降级**：直接通过会话 D-Bus 调用 `org.freedesktop.Notifications`（带 `transient=true` 与 `x-canonical-private-synchronous=clevo-cc-osd`，连按时原地刷新、不污染通知历史）；无桌面环境或无通知守护进程时自动降级为纯文本日志，不报错、不崩溃。

> **关于 P15 23 硬件 Fn 键（DSDT 实测说明）**：在 COLORFUL P15 23 的 DSDT 中，ACPI 设备 `DCHU` 的 `HKDR` 标志在 Linux 下默认为 `0`，因此固件内建的屏幕亮度（`Video Bus`）、音量与基础 Fn 组合直接走 Linux 标准内核输入子系统，不会被本驱动劫持或冲突。用户可以将任意空闲组合键（如 `Super+Alt+P/F/K/C/S`）或 `keyd`/`kanata` 映射出的 `KEY_PROG1..4` / `F13..F24` 绑定到 `clevo-cc` 动作。

---

## 2. 支持的热键动作

随时运行 `clevo-cc hotkey list` 查看完整列表：

| 动作名 | 需 `--apply` | 行为说明 |
|---|---|---|
| `cycle-perf` | 是 | 在固件支持的标准性能模式间循环（永不自动进入 `mode4`） |
| `set-perf:<mode>` | 是 | 切到指定性能模式（`quiet` / `pwrsaving` / `entertainment` / `performance` / `mode4`） |
| `toggle-fan-max` | 是 | 在 `max` 全速与上次风扇模式（默认 `auto`）之间切换 |
| `cycle-fan` | 是 | 按 `auto` → `quiet` → `maxq` → `max` 循环 |
| `set-fan:<mode>` | 是 | 切到指定风扇模式（`auto` / `quiet` / `maxq` / `max` / `custom`） |
| `toggle-kbd-backlight` | 是 | 开关键盘 RGB 背光（`off` ↔ `static`，先探测能力，不可用时报错拒绝） |
| `kbd-brightness-up` | 是 | 键盘 RGB 亮度 +25%（上限 100%） |
| `kbd-brightness-down` | 是 | 键盘 RGB 亮度 -25%（降至 0% 时关闭） |
| `open-ui` | 否 | 非阻塞启动控制中心 UI（优先 `$CLEVO_CC_UI_BIN`，依次查找 `clevo-cc-ui-electron`、`clevo-cc-ui`；无图形会话优雅跳过） |
| `show-status` | 否 | 只读查询当前性能/风扇模式、CPU/GPU 转速与温度并弹 OSD |

---

## 3. 三种接入方式（按推荐顺序）

### 方式一：KDE Plasma / GNOME 桌面快捷键（最简单、免额外权限）

无需加入 `input` 组、无需常驻监听进程，直接在桌面设置里添加自定义快捷键并绑定单次触发命令：

```bash
# 循环性能模式并弹 OSD
clevo-cc --transport dbus hotkey trigger cycle-perf --apply --osd

# 一键最大风扇 / 还原
clevo-cc --transport dbus hotkey trigger toggle-fan-max --apply --osd

# 开关键盘 RGB 背光
clevo-cc --transport dbus hotkey trigger toggle-kbd-backlight --apply --osd

# 打开控制中心 UI
clevo-cc --transport dbus hotkey trigger open-ui --osd

# 只读状态弹窗（无需 --apply，不触发 PolicyKit）
clevo-cc --transport dbus hotkey trigger show-status --osd
```

先省略 `--apply` 运行一次可做 dry-run 预览；也可单独测试桌面 OSD 弹窗与无桌面降级：

```bash
clevo-cc hotkey notify --summary "Clevo Control Center" --body "OSD 通知测试"
```

### 方式二：配合 `keyd` / `kanata`（支持键位重映射与宏）

需要把单键/Fn 层重映射为标准功能键，或需要录制/回放文本与组合键宏时，直接复用 `keyd` 或 `kanata`（示例模板已放在仓库 `packaging/hotkeys/`）：

- **`keyd` 示例**：[`packaging/hotkeys/keyd.conf.example`](../packaging/hotkeys/keyd.conf.example)（示范自定义层映射到 `prog1..prog4`/`f13` 及原生 `macro(...)`）。
- **`kanata` 示例**：[`packaging/hotkeys/kanata.kbd.example`](../packaging/hotkeys/kanata.kbd.example)（示范 `layer-while-held` 输出 `f13..f17`）。

由 `keyd`/`kanata` 输出的标准键码，既可在 KDE/GNOME 快捷键里绑定 `hotkey trigger`，也可交给方式三的 `hotkey watch` 监听（在 `hotkeys.toml` 中设置 `devices = ["keyd"]` 或 `devices = ["kanata"]`）。

### 方式三：常驻只读 `evdev` 监听器（独立于桌面环境）

如果使用无内建快捷键管理器的窗口管理器，或想在配置文件中集中管理绑定：

1. 生成默认配置并检查语法：

   ```bash
   clevo-cc hotkey init-config
   clevo-cc hotkey validate
   ```

   默认配置文件位于 `~/.config/clevo-cc/hotkeys.toml`（遵循 `$XDG_CONFIG_HOME`），支持组合键（如 `Super+Alt+P`、`Ctrl+Shift+F12`）、功能键（如 `KEY_PROG1` / `XF86Launch1`、`KEY_KBDILLUMTOGGLE`）以及原始键码（`KEY_<decimal>`）。

2. 检查候选输入设备与只读权限：

   ```bash
   clevo-cc hotkey devices
   ```

   若 `/dev/input/event*` 对当前用户不可读，可将用户加入 `input` 组并重新登录：

   ```bash
   sudo usermod -aG input "$USER"
   ```

3. 前台先做干跑验证，再启用 `--apply` 或安装 systemd **用户**服务：

   ```bash
   # 先不带 --apply 测试按键识别与 OSD
   clevo-cc --transport dbus hotkey watch

   # 确认无误后带 --apply 运行，或安装用户级自启动服务：
   mkdir -p ~/.config/systemd/user
   cp packaging/systemd/clevo-cc-hotkey.service ~/.config/systemd/user/
   systemctl --user daemon-reload
   systemctl --user enable --now clevo-cc-hotkey.service
   ```

---

## 4. PolicyKit 授权与可选免密规则

默认策略 [`packaging/polkit/org.clevo.CC.policy`](../packaging/polkit/org.clevo.CC.policy) 对所有写操作使用 `auth_admin_keep`（首次操作需管理员密码，短时间内会话自动缓存）。

如果你希望热键在**本机活跃桌面会话**中免密切换性能模式、风扇模式和键盘灯，可审阅并手动安装可选规则示例：

```bash
sudo install -m 0644 packaging/hotkeys/90-clevo-cc-hotkeys.rules.example \
  /etc/polkit-1/rules.d/90-clevo-cc-hotkeys.rules
```

该规则仅对本地活跃会话的 `wheel`/`sudo` 组放行 `set-perf-mode`、`set-fan-mode`、`set-keyboard`，**不会放行**高风险的 `set-mux-mode`、`set-fan-curve` 或 `set-charge-thresholds`。

---

## 5. 诊断排查

运行 `clevo-cc --transport dbus doctor` 会一并检查以下只读项：

- `hotkey.config`：校验 `hotkeys.toml` schema、键位与动作是否合法（未创建时为 `Skip`）；
- `hotkey.evdev`：不打开设备节点、仅按有效用户权限检查候选键盘设备可读性；
- `hotkey.osd`：无激活探测会话总线上的 `org.freedesktop.Notifications` 是否就绪（无桌面环境时为 `Skip`，并说明将优雅降级为日志）。
