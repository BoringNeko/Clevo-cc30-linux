> ⚠️ **构建包未经测试，不保证可用。** 仅作方便尝试，请自行评估风险。
> AppImage **仅包含 UI 界面**（不含守护进程与内核驱动）。

### Add

- 添加 Boost（增强） 模式，解锁 180w 整机功耗限制
- 添加内核 H2RAM 状态回读，冷启动可直接回读 EC 真实性能模式
- 添加休眠唤醒自动重放及开机/唤醒 15 秒延迟状态复检

### Alt

- 风扇直读与显卡模式改为跨 BIOS 版本通用探测

### Fix

- 修复内核升级后 DKMS 新内核编译失败的问题
- 修复内核模块冷启动尚未写入性能模式时读回报错的问题

### Note

- **Boost 模式 仅推荐已更换 230 W 及以上电源适配器**的机器使用，完整释放功耗需先完成 BIOS 隐藏菜单功耗墙前置配置（见 [clevo-ec-mode4-switcher](https://github.com/BoringNeko/clevo-ec-mode4-switcher) 与 `docs/mode4.md`）
