> ⚠️ **构建包未经测试，不保证可用。** 仅作方便尝试，请自行评估风险。
> AppImage **仅包含 UI 界面**（不含守护进程与内核驱动）。

### Add

- 新增可选的 **EC Mode 4** 性能模式（控制中心显示为 **Boost**、托盘显示为 **增强**、CLI/sysfs 为 `mode4` / `0x42`），可绕过 EC 硬编码的 180 W 降功保护（`_Q6C`）并启用更强的 EC Boost 风扇曲线
- 新增内核 H2RAM 状态回读（`ec_perf_reg`）与 `clevo-cc doctor` 检查，冷启动可直接回读 EC 真实性能模式
- 新增休眠唤醒（`PrepareForSleep`）自动重放及开机/唤醒 15 秒延迟状态复检，避免睡眠或启动阶段被固件重置

### Alt

- 风扇转速直读（`fan_periods`）与显卡模式（MUX）改为跨 BIOS 版本通用探测，不再绑定单一 BIOS 版本号（已在 `1.07.09COLO1` 验证通过；其他蓝天机型可传 `clevo_cc.force_mux=1` 解锁 MUX 写入）

### Fix

- 修复内核升级后 DKMS `Makefile` 未遵循 `KERNELRELEASE` 导致针对新内核编译失败的问题
- 修复内核模块冷启动尚未写入性能模式时 `platform_profile` 读回报错的问题

### Note

- **Boost / EC Mode 4 仅限已更换 230 W 及以上电源适配器**的机器使用，完整释放功耗需先完成 BIOS 隐藏菜单功耗墙前置配置（见 [clevo-ec-mode4-switcher](https://github.com/BoringNeko/clevo-ec-mode4-switcher) 与 `docs/mode4.md`）
- 桌面 `platform_profile = performance` 仍保持普通性能档（`2`），不会自动进入 Mode 4
