# Valkyrie HUD 0.4.0 Core Preview：本机审阅

这不是公开发布批准。Core 不包含传感器桥、LHM、PawnIO、设备驱动或完整 Microsoft WebView2 Runtime。不寻找、启动或读取本机已有传感器桥；无数据字段显示 N/A。

- 编辑器静态链接 `webview2-com-sys 0.39.1` 所带 Microsoft WebView2 SDK **1.0.3800.47** x64 Loader，其静态库与 Microsoft [官方 NuGet SDK](https://www.nuget.org/packages/Microsoft.Web.WebView2/1.0.3800.47) 同名文件逐字节一致。此 Loader 不等于完整 Runtime。[SDK 原始声明](WEBVIEW2-LOADER-LICENSE.txt)保留在本目录；缺 Runtime 时，只使用 [Microsoft 官方 Runtime](https://developer.microsoft.com/en-us/microsoft-edge/webview2/)。
- HIDAPI Rust 包的 MIT 元数据不代表内含 C 实现的许可。随包保留 [上游内含 C 实现的 BSD 许可选项](HIDAPI-BSD.txt)，与另需安装的 legacy libusb-win32 驱动/DLL 是两件事。Core 不附带驱动、Zadig 或 libusb0.dll，不自动安装任何一项。
- 字体为得意黑、思源黑体、JetBrains Mono，文件与固定上游发布对应字节一致。各自 OFL 文本、作者声明和出处见 `assets/fonts/open/`。
- 本文仅保留 Core 的历史依赖记录，不是新 Windows 成品的包装选项。当前唯一成品不随附 FFmpeg；见 `SENSOR-REVIEW-THIRD-PARTY.md`。
- 其余 Rust 依赖核对、MPL 源码提供、项目自身许可和真机接受度尚有发布门槛；候选不附一份自称完整的第三方声明。详见项目内 `docs/RELEASE-READINESS.md`。

- fontdue 0.9.5 on-demand geometry patch (MIT OR Apache-2.0 OR Zlib): [full upstream licenses and attributions](FONTDUE-NOTICES.txt).
