# V360 HUD Studio

**0.5.0-rc.1（内部候选）**：关闭编辑器可保留草稿并释放界面；新版登录启动入口可不加载 WebView2。需要额外的传感器权限时，可选择仅为本次采样桥授权，编辑器保持普通权限。实际读数、硬件确认与整体内存必须分别验证。见 [RC1 构建与复核](docs/RC1-REVIEW.md)。


适用于Windows x64 的非官方瓦尔基里水冷屏编辑器和推屏工具。已验证的 V360 型号；同芯片其他屏幕未验证。自 0.5.0-alpha.4 起，项目自有代码按 [MIT + No Capture License 1.1](LICENSE)（MITNC-1.1，源码可用，非 OSI 开源许可）提供。量产图标、Logo 与默认背景另行授权，不在此源码包；源码附带由简单几何生成的中性预设，不影响构建和功能。

## 使用成品

完整解压一个 Windows x64 便携 ZIP，在同一目录双击 `valkyrie-hud-editor.exe`。除设备和 Windows 的外部前置条件外，不需要再取第二个程序包，也不需要安装 Rust、.NET SDK 或 FFmpeg。软件不会安装驱动、下载依赖或提权。

- **编辑器首次缺 WebView2**：窗口出现前提示，允许自行打开 [微软 WebView2 官网](https://developer.microsoft.com/en-us/microsoft-edge/webview2/) 选择 Windows x64 Evergreen Runtime。
- **推屏缺系统 USB 驱动或 x64 DLL**：在「连接与设置 → 检查连接」查看设备、接口与 DLL 各自结果。可查看 [libusb-win32 上游历史资料](https://sourceforge.net/projects/libusb-win32/files/libusb-win32-releases/1.2.2.0/)；不能把仅检测到 DLL 当成驱动兼容或实屏写入确认。请勿复制其他机器的系统 DLL。
- **本地 MP4 视频**：先用 Windows 自带的 [Media Foundation](https://learn.microsoft.com/en-us/windows/win32/medfound/supported-media-formats-in-media-foundation)，能解出首帧就不调用 FFmpeg。如果系统解不了，再从 [FFmpeg 项目列出的 Windows 构建](https://ffmpeg.org/download.html#build-windows) 自行下载、解压，在「连接与设置」内选择自己的 `ffmpeg.exe`。不配置外置程序也能编辑静态布局；没有可用解码器时不能应用相应视频场景，屏幕保留上次有效场景。
- **采样缺 PawnIO**：依赖它的部分 CPU、主板或风扇读数可显示 N/A，编辑和推屏仍可用。如需该功能，可自行查阅 [PawnIO 官网](https://pawnio.eu/) 的签名官方版。不会自动提权。
- 保存布局不改变实屏，应用到屏幕之后才换画面。右上角 × 只关闭编辑器界面，托盘「退出」才结束后台任务；未保存草稿可从托盘恢复。

## 从干净源码构建

需要 Windows x64、Rust MSVC 工具链和 Visual Studio C++ Build Tools。Python 只用于复核/重建占位图标和背景，不是使用或编译软件的必需依赖。两个 Cargo.lock 固定依赖。以下不启动软件或连接硬件：

1. `build.cmd build --release --locked --target x86_64-pc-windows-msvc --features portable,sensor-review`
2. `build.cmd build --release --locked --target x86_64-pc-windows-msvc --features portable,sensor-review --manifest-path editor\Cargo.toml`
3. `powershell -NoProfile -ExecutionPolicy Bypass -File packaging\build-portable.ps1 -BridgePackageCache <锁定的 NuGet 缓存>` 组装唯一的 Windows x64 便携审阅包；不上传。构建不下载、编译或打包 FFmpeg。
4. 第三方对应源码与通知是许可证配套材料，不是第二个可运行成品。源码档内的中性资源可用 `python tools/generate-neutral-assets.py --check` 检查；原品牌作为另授权的成品资产，不从这个源码包复制或分发。验收通过不等于可公开发布，见 [构建和审阅流程](docs/BUILD-PUBLIC-WINDOWS.md)。

## 许可与沿用

见 LICENSE、LICENSING-SCOPE.md 和 docs/PROTOCOL-ORIGINS.md。


## 编辑器里的图片与视频

在右侧属性选择图片或视频元素，点击「浏览素材…」选择 Windows 上的本地 PNG 或 MP4。编辑器会把它复制到当前布局旁的 \`hud-imports/\`，填入相对路径并刷新草稿预览；原文件不改、不覆盖，不会自动保存、推屏或应用。取消选择无改动。手填只接受相对于当前布局的路径，可按 Enter 预览。对尚未写入的路径输入，按 Esc 或用「撤销输入」；清空路径后也能删除该元素。未提交的其他属性会保留，并在需要时提示先处理。

新布局另存为其他目录时，只随布局复制它仍使用的、通过浏览明确导入的素材。一个普通目录中的导入副本可作为该布局的本地素材保留；删除元素不会删除磁盘文件。单独移走 JSONC 时应同时移动它引用的素材。


## 全屏背景

可在图片、视频元素点击「设为背景」，把它从普通图层移入唯一的全屏背景；也可在左侧「浏览背景…」直接选 PNG/MP4，将它导入并替换背景。背景保持比例，默认居中裁切到 480×480，再按实际可视圆裁掉四角。原有安全区蒙版仍限制普通层，背景可以填到安全区以外、更靠近圆屏边缘。清除背景只改草稿，未继续修改草稿时可撤销最近一次背景操作。不会自动保存、应用、推屏或删除原素材。

选好背景后，在右侧「调整背景」打开圆形取景。拖动或按方向键改变裁切位置，滑块可从 100%（最小铺满）放大到 300%；「重置为居中」恢复 100% 与居中。取景时视频定格一帧，只在此窗口预览背景；完成或取消后回到正常的合成预览。确认只改一笔草稿，未改变前景或实屏，取消不改变草稿；保存后再次打开会保留取景。

JSONC 可选根属性 backgroundMedia，形如 {"type":"image","path":"hud-imports/my-background.png"}（视频用 video 与 .mp4）。可在 backgroundMedia 内加可选的 "view":{"zoom":150,"panX":-500,"panY":0}；zoom 为 100–300 的整数百分比，panX/panY 为 −1000 至 1000 的整数裁切位置，0 为居中。没有 view 的旧背景保持默认居中铺满。布局没有此属性或属性为 null 时，保持原样。仍用旧版本试用时请使用不含这个新属性的旧布局或其副本。
