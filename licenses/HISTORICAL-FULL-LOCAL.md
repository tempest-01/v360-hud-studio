# Full Local 第三方组件记录

**仅供本机使用。不要公开分发这个包。**

- `runtime/lhm/` 的 27 个托管 DLL 已逐个与 [LibreHardwareMonitor v0.9.6 官方发布](https://github.com/LibreHardwareMonitor/LibreHardwareMonitor/releases/tag/v0.9.6) 核对 SHA‑256，26 个也与相应 NuGet 包文件匹配。版本、散列、来源和包内路径见 `LHM-INVENTORY.tsv`。
- 上游主库标 MPL‑2.0；Aga.Controls、PawnIO、HidSharp 及其他依赖保留各自许可。随附上游许可和第三方通知；它们不等同于自制桥许可。上游库含 PawnIO 模块，旧 Full 无独立驱动安装件。
- 自制桥 C# 和 EXE 不属于 LHM 官方包；旧配置是 LHM 0.9.6 官方配置的改名副本。维护者已确认原桥为其委托 DSH 编写；旧 EXE 原始构建不可复现，桥自身许可仍未确认。新桥另有独立的本机验证产物，不能据此发布旧桥。
- DLL 内 12 个 PawnIO 资源均对应 LHM 固定树，而且全量逐字节匹配 PawnIO.Modules 0.2.2 官方 ZIP；0.1.6 只匹配 2 个。对应提交、源码和许可见 `LHM-PAWNIO-EMBEDDED.tsv` 与 `LHM-PAWNIO-0.2.2-PROOF.json`；此证据并非发版授权。
- 字体来源和 OFL 正文见 `assets/fonts/open/`。本文件仅保留旧 Full Local 的历史源证据，不是当前出包入口。新 Windows 成品不随附 FFmpeg，见 `SENSOR-REVIEW-THIRD-PARTY.md`。

- fontdue 0.9.5 on-demand geometry patch (MIT OR Apache-2.0 OR Zlib): [full upstream licenses and attributions](FONTDUE-NOTICES.txt).
