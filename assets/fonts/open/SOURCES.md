# HUD 字体来源与许可

以下版本来自随项目分发的字体文件 `name` 表。SHA-256 对应本目录中的字体文件。

| 字体文件 | HUD 用途 | 版本和上游发布 | 许可全文 |
| --- | --- | --- | --- |
| `SmileySans-Oblique.ttf` | 中文主标题 | 得意黑 2.0.1，atelierAnchor [v2.0.1](https://github.com/atelier-anchor/smiley-sans/releases/tag/v2.0.1) | [SmileySans-OFL.txt](SmileySans-OFL.txt) |
| `SourceHanSansSC-Bold.otf` | 简体中文标签和拉丁文案 | 思源黑体 2.005，Adobe [2.005R](https://github.com/adobe-fonts/source-han-sans/releases/tag/2.005R) | [SourceHanSans-OFL.txt](SourceHanSans-OFL.txt) |
| `JetBrainsMono-Bold.ttf` | 数值、单位和底部指标标签 | JetBrains Mono 2.304，JetBrains [v2.304](https://github.com/JetBrains/JetBrainsMono/releases/tag/v2.304) | [JetBrainsMono-OFL.txt](JetBrainsMono-OFL.txt)，[作者名单](JetBrainsMono-AUTHORS.txt) |

三款字体均采用 SIL Open Font License 1.1（`OFL-1.1`）。随程序分发时应保留各自的版权声明和许可全文。得意黑的保留字体名称为 `Smiley` 和 `得意黑`，思源黑体的保留字体名称为 `Source`。详见对应许可。

```text
b447d7e781f08bc95c4c9f23ba71ed2b8ebb639aa7184485c71c4ca5afcd25c4  SmileySans-Oblique.ttf
df2b90f5bcc6d01dfc964cec5f6d535d6b6aebd26ed7fd79a9c1b3f2112fcb6b  SourceHanSansSC-Bold.otf
5590990c82e097397517f275f430af4546e1c45cff408bde4255dad142479dcb  JetBrainsMono-Bold.ttf
```

程序内置上述三款字体。内置字体解析失败或缺少界面必需字符时，程序会报告原因，并尝试读取 Windows 字体目录中已安装的备用字体。
