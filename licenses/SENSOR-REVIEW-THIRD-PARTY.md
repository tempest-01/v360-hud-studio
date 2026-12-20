# Valkyrie HUD 新版自用版 • Local Review

本包不公开分发。新版桥位于 `runtime/sensor-review/`，不是旧 FullLocal 的 `lhm-bridge.exe`，也不是公开 Core 的一部分。按已写帧布局的读数需求或前台诊断控制桥，也可在编辑器里明确手动启停。启动和停止采样不等于启动或停止 USB 写帧。

- [LHM 0.9.6](https://www.nuget.org/packages/LibreHardwareMonitorLib/0.9.6) 及 11 个锁定的依赖 DLL、构建和来源证明在传感器目录，桥源码伴随包单独保留。此档没有旧桥或独立 PawnIO 驱动安装器。
- LHM DLL 有 12 项内嵌 PawnIO 资源。它们与 LHM 固定树及 [PawnIO.Modules 0.2.2 官方发布 ZIP](https://github.com/namazso/PawnIO.Modules/releases/tag/0.2.2) 都逐字节一致；对应源码版本已固定，不能沿用旧说明的 0.1.6。LHM 许可不能替代适配器自身许可。
- [WebView2 Loader 声明](WEBVIEW2-LOADER-LICENSE.txt)和 [HIDAPI BSD 声明](HIDAPI-BSD.txt)同目录。完整 WebView2 Runtime、libusb0 和硬件驱动不随包，软件不安装或替换这些系统组件。
- MP4 优先使用系统 Media Foundation；产品和源码均不随附 FFmpeg，也不含只为旧 FFmpeg 构建服务的 zlib/MinGW 材料。自行获取的外置 FFmpeg 适用自己的许可。其他依赖原有的 Zlib 许可声明与实际使用的 Rust `zlib-rs` 不因此删除。保留本机审阅边界；媒体可用性不构成 codec 专利或公开分发许可。

- fontdue 0.9.5 on-demand geometry patch (MIT OR Apache-2.0 OR Zlib): [full upstream licenses and attributions](FONTDUE-NOTICES.txt).
