# 0.5.0 · 发行物料及权利边界

适用于本仓库的 Windows x64 三件套，**不适用于任何 Portable-Review ZIP**。0.4.0 自有源码继续按其原 MIT 许可；0.5.0 自有代码按根 LICENSE（[MITNC-1.1](https://github.com/the-shop/mitnc/blob/v1.1/LICENSE)，非 OSI 开源）。其他材料的授权不变。不声称取得所有司法辖区的专利授权。用户决定发行与本脚本的技术核验为不同步骤。

|实际材料|许可、依据与随包履行|
|---|---|
|独立 C# 采样桥及 Rust 程序|已确认自研 aio-hud/DSH 迁移，自有部分 MITNC-1.1。中性源码完整；配套源码含五份 C# 文件、编译参数、配置、manifest、NuGet 锁、通知。只使用普通用户编辑器；用户主动请求增强采样时只提升经完整性核验的桥。|
|LibreHardwareMonitorLib 0.9.6，DiskInfoToolkit 1.1.2，BlackSharp.Core 1.0.7，RAMSPDToolkit-NDD 1.4.2|均为未改动的 MPL-2.0 DLL。[LHM 固定源码](https://github.com/LibreHardwareMonitor/LibreHardwareMonitor/tree/3d331e3370efb858411f19511373eff65a218701)、[MPL §3](https://www.mozilla.org/MPL/2.0/)。附件内逐一保留对应源码、版权和许可；源码锁记录上游 commit、摘要、剔除的**非本构建输入**。NDD 构建不嵌入 WinRing0 或自身的 SMBus 模块。DiskInfoToolkit 的 PCI/USB 数据库按其独立 BSD 选项保留归属、通知、版本和许可，不因外层 DLL 使用 MPL 而忽略。|
|LHM 内嵌 12 个 PawnIO.Modules 0.2.2 字节码|未改动；[上游固定源码、头文件及 COPYING](https://github.com/namazso/PawnIO.Modules/tree/e12a858d952461ee2e919897cacbff7f905fe370)，[上游签名成品](https://github.com/namazso/PawnIO.Modules/releases/tag/0.2.2)。库模块为 LGPL-2.1-or-later，头文件保留原声明。逐项比对嵌入字节、上游成品及编译输入，附件提供完整对应模块源码和构建工作流、LHM、桥及重建说明。独立系统驱动并不随包。|
|其余实际运行 DLL|HidSharp 2.6.4 Apache-2.0（保留原许可证/声明）。七个 Microsoft System.* DLL 的版本、SHA、原始 NuGet 来源逐行见 sensor-bridge/nuget-lock.json；保留 MIT 及适用的第三方通知。Roslyn、net472 reference assemblies 是构建工具而非运行附件；System.Management 由 .NET Framework 提供。|
|Rust、SDK、字体|实际 Windows 依赖用普通/构建依赖图与两份锁复核；完整逐组件通知与来源：companion/compliance/provenance/RUST-LOCKED-WINDOWS.json。五个 MPL crate 随附原始 .crate；本地修改的 fontdue 0.9.5 随附**本版源码及修改说明**，保留原始许可选项。WebView2 Loader 与 HIDAPI 随各自的 BSD 通知，系统 WebView2 Runtime 不随包。三套字体、版本和官方链接见 assets/fonts/open/SOURCES.md；按原 OFL-1.1 原样分发，不重命名、不另售、不改授权。|
|商标、品牌及协议|产品使用获授权成品图标，源码使用中性图标，不含私有主图、个人布局或私有构建覆层。成品授权不等于独立再利用图标的许可。V360 是适配设备名称，非官方软件。协议来源与对应 MIT 权利声明见 docs/PROTOCOL-ORIGINS.md、licenses/protocol/；不使用原厂软件、驱动或其他项目的二进制。|
|前置项与媒体|USB 内核驱动和 libusb0.dll、独立 PawnIO 驱动、WebView2 Runtime、Windows Media Foundation、用户可选的 FFmpeg 不随包，许可不代授，不代为下载或安装。无 FFmpeg / H.264 解码器二进制；调用系统组件或用户另装 FFmpeg 不构成对具体用途的专利担保。|

### 替换与重建

附件中的 `CORRESPONDING-SOURCE-REBUILD.md` 和上游工程说明对应 LHM/PawnIO 的构建。零费用在本 Release 同处取得全部对应材料；无需注册额外许可。对 LGPL 覆盖的库，以及在适用范围内为个人修改和调试这些修改进行的逆向工程，本项目不以首方条款或商标条款限制这些权利。其余单独作品仍受各自条款约束。这不是让用户把未知 DLL 放入含管理员权限的进程：普通权限使用及源码可重建；分发成品的增强权限入口仅接受该版固定组件。官方驱动是否接受修改模块取决于其独立签名政策，本项目不更改它或 Windows 安全策略。

### 可复核范围

正式发行使用独立入口 `packaging/public-release.py`。审阅产物及 `release-audit.ps1 -CheckPublicRelease` 拒绝审阅包的行为不变。正式构建从已提交的干净源树与锁定品牌输入重新编译；核对成品和源码、许可原文、上游源码哈希及运行 DLL。组包和校验不负责网络发布，也不是法律意见、行政许可或对所有硬件的认证。真实提权操作未在此次重做；约 50 MB 的后台内存是长期目标，不作发版承诺。
