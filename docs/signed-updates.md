# Ebot-r 签名更新与发布

## 四方评审结论

| 参与方 | 采纳的建议 |
| --- | --- |
| Gemini | 两区词表整体验证、一起切换，保留上一份可用快照，拒绝低修订号 |
| DeepSeek V4.1，经 WorkBuddy 配置的模型路由 | 整包和差量共用签名清单，合成后再验新程序，用户词表独立存放 |
| WorkBuddy 内置 CLI，使用已配置的 Auto 路由 | 新程序界面启动后再确认交接，早退时恢复本次备份 |
| Codex | 分离程序和数据签名用途，复用 R2、GitHub 和 .ebdp，远程词表不能指定文件路径或加载代码 |

对 Snow 3.0.14 的本地只读检查发现独立内核文件、暂存目录检查、替换重试、备份及更新日志相关标记。静态标记不能证明执行时的所有分支。签名方式、JSON 热更新和停用策略来自本项目设计，没有沿用对方文件、密钥或服务器。

## 首次上线

签名工具使用 PowerShell 7 与 Node.js。当前工作区已有公钥 `tools/update-public.hex`。本机发布私钥由当前 Windows 用户的 DPAPI 保护，文件在 `%LOCALAPPDATA%\EfootballBeta\update-ed25519.dpapi`。请在迁移用户或重装系统前做好受控密钥备份。仅复制 DPAPI 文件不能保证跨机恢复。切勿提交私钥、将它打包进程序或输出到日志。

仅全新且没有任何现存公钥的项目才运行 `./tools/sign-update.ps1 init`。已发布的客户端只认可编译时固定的公钥。丢失私钥后需要通过独立可信渠道重新分发内置新公钥的客户端。

GitHub Actions 需要名为 `EBOT_UPDATE_KEY` 的 Secret，值为 Ed25519 PKCS#8 DER 的 Base64 文本。仅在确认目标仓库、发布权限及受保护的分支和标签后，由发布管理员在本机执行下面的 PowerShell 命令。命令会把密钥交给指定仓库的 GitHub Actions，执行前请核实目标。此步骤没有自动执行。

```powershell
$path = Join-Path $env:LOCALAPPDATA 'EfootballBeta\update-ed25519.dpapi'
[Convert]::ToBase64String([Security.Cryptography.ProtectedData]::Unprotect([IO.File]::ReadAllBytes($path), $null, 'CurrentUser')) |
    gh secret set EBOT_UPDATE_KEY --repo abababaaaa/efootball-bot
```

先在测试渠道演练，再发正式标签。没有 Secret 时发布工作流会停止。旧版本可通过原有 JSON 升级，但首次升级仍受旧客户端校验能力限制，建议首个带公钥的版本通过可信渠道分发。新客户端不会安装缺失签名的历史包。没有配置 R2 时程序更新仍可走 GitHub，词表更新需要主源。

## 只发布 OCR 纠错词表

1. 修改 `updates/lexicon.json`，每次都增加正整数 `revision`。两个区服分别使用 `cn` 和 `intl`，每个区服必须出现在 `regions` 或 `retired_list` 中且只出现一次。初始模板没有业务纠错规则。
2. 先用实际识别样本验证替换效果。每区最多 1024 个别名和保护词合计，每个字符串限 256 个 UTF-8 字节。匹配 `never_rewrite` 时保护整段文字。
3. 提交到 main 触发 `lexicon.yml`，或手动运行工作流。只改该文件无需重发 exe。手动签名可用 `./tools/sign-update.ps1 lexicon updates/lexicon.json lexicon.signed.json`，上传签名结果至 R2 根目录，缓存策略用 `no-cache`。
4. 启动时检查更新或手动点“检查更新”会独立拉取词表。每份签名快照上限 256 KiB。下次开始挂机时按本机分区词表、本机通用词表、已验证托管分区、内置规则的顺序选择。用户词表整份优先。已开始的会话不变。
5. 回退内容时使用更高修订号重新发布。停用国际服时保留国服完整配置，从 `regions` 中移除 `intl`，加入 `"retired_list": ["intl"]`。该操作只停用托管词表，用户文件不变。

快照存放在 `data-beta/hotfix/`，每次加载都重新验签。当前文件损坏时尝试 `previous.json`。修订号保护以本机仍可验证的缓存为准，首次安装和清空缓存后没有本机历史基线。此机制只覆盖 OCR 词表，礼包码等原有独立数据源保持原流程。

## 程序发布与恢复

标签工作流将程序和差量补丁的大小、摘要及版本写入清单。GitHub 使用 `Ebot-r.exe` 与 `latest-rust.signed.json`，R2 使用带版本的程序名和 `latest-rust.signed.json` 或 `latest-rust-pre.signed.json`。旧的无签名 JSON 仅供旧客户端过渡。签名信封的 payload 为 UTF-8 JSON 字符串，sha256 为该字符串的小写十六进制摘要，signature 为 Ed25519 签名的十六进制。签名消息为 `Ebot-r/v1/<用途>`、一个 LF 及摘要，用途为 app 或 lexicon。

客户端确认安装后才下载程序。差量基线、补丁、合成结果任一不符就回退到同一清单的整包。替换失败或创建进程失败时还原本次备份。旧实例退出界面并释放单例锁后，最多等待 35 秒确认新界面首次心跳。确认前子进程退出且新旧文件摘要仍匹配时，恢复旧版并尝试重启。超时而进程仍在运行时保留备份，不强杀进程。断电、程序挂死和已确认之后的崩溃不保证自动恢复。

排障先查 `data-beta/last-update.log`。人工恢复前关闭程序，核实同目录的 `.old` 或带进程号的备份对应正确版本，保留故障程序副本后再还原。
