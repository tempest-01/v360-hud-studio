# 协议及产品参考补记

hogancv/valkyrie-240-lcd 不只是交叉验证：本项目 src/hid_reports.rs 与 docs/PROTOCOL.md 记载，使用经该项目获得的官方 MSDisplayAddon 启动数据；将锁定代码按研究中的屏幕模式静态展开后，当前运行资产的 76 个报告及读回位逐项与之相同。这里不包含新的硬件操作步骤。Hogan 在锁定实现的注释中进一步把序列结构归于 itsmylife44/LcdFusion 的 ValkyrieHidInitializer；为此保留两者原始 MIT 版权声明和许可证。登记的固定许可提交并不冒充能确定上游作者当时使用的所有 checkout。

Fakinvisibility/b360gt-driver 是初期协议/传输实现参考，现行版未采用其 81 条初始化序列。其他共享字段和传输流程还不能从协议值相似推出是否转录代码表达。ZGMFX01A/MythCool-Lite 是 Tauri、外部媒体处理及桌面形态参考；其私有的设备核心不在候选内。早期研究曾使用独立自建的 FFmpeg，不是初期参考应用里的 EXE。当前候选不随包提供 FFmpeg，优先用 Windows 原生解码，然后才尝试用户自行选择的外部程序。为方便审阅，两个公开参考的 MIT 版权声明也原样附入，不表示把参考程序打进本包。

Hogan 的协议说明还引用了 rhgndf/ms912x 的 GPL-2.0-only 驱动作为部分帧头布局、字段和数值的参考。找到资料引用不能证明本程序搬运 GPL 代码，也不能证明不存在；独立复核未发现 ms912x 的 C 驱动实现、packed C 结构或固定点颜色转换随现行源码纳入。相同公开协议字段不据此推定移植，保留对应 MIT 参考链，并在修改兼容层时复核新增引用。
