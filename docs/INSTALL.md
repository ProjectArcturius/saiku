# 安装 Saiku

本版发布 `saiku`（派工 CLI + 调度者 skill + 模型信息库）。TUI / GUI 已迁往独立
仓库 `saikudeck`；本仓二进制无参数运行只打印用法。

**从 0.x / 旧发布升级**：先关掉所有正在运行的 `saiku`，删掉旧的安装目录（Cargo 目录或 `Programs\Saiku`）。
第一次运行 `saiku` 时，旧安装留下的用户目录会原地改名为 `saiku`（配置、密钥、运行时与会话一起搬）；
如果旧进程还占着文件，`saiku` 会拒绝启动并说明原因，而不会建一套空目录。

## Windows x64

以 release 页面为准；1.2.1 的文件名是 `saiku-1.2.1-windows-x86_64-setup.exe`，双击安装。默认装到
`%LOCALAPPDATA%\Programs\Saiku`，只改当前用户的 PATH，无需管理员权限。
安装后**重新打开终端**，运行 `saiku --version`。也可用 Windows「已安装的应用」卸载；
卸载只移除程序和安装器添加的 PATH，保留配置、密钥、运行时和会话。
新安装目录放在用户 PATH 首位，避免继续启动 Cargo 目录中的旧 `saiku`。

ZIP 版：解压 `saiku-1.2.1-windows-x86_64.zip`，双击 `install.cmd` 即可安装到同一用户目录并加入 PATH，
卸载时运行安装目录里的 `uninstall.cmd`。也可直接用 `./saiku.exe`，作为便携程序使用。
不要把它解压到项目目录；两种安装方式选一种，不要混用升级。

使用 Windows Terminal。旧 conhost 中文代码页对 `■`、`·` 等字符的宽度处理可能错位。
安装包未做代码签名；校验 release 的 `SHA256SUMS-windows.txt` 后再安装。
本轮安装环境对 Setup 子进程的用户 TEMP / 开始菜单 / HKCU 写入返回「拒绝访问」；
Setup 已编译并验证解压，完整向导安装仍待普通桌面环境验收。ZIP 的脚本安装、PATH 更新与卸载恢复已实测。

## 首次配置（所有平台）

先安装 **Node.js 24 或更高版本（含 npm）**、Git，再运行：

```text
saiku config init
saiku runtime install
saiku auth set opencode-go
```

`auth set` 后粘贴密钥，回车后发送 EOF：Windows 用 Ctrl+Z 再 Enter；Linux 用 Ctrl+D。
密钥保存在用户的 `auth.json`，不要写进项目或 `saiku.json`。如果已有 OpenCode 凭据，
也可用 `saiku auth import-opencode`。

默认配置使用 `opencode-go/deepseek-v4.1-flash`，需要对应的订阅/密钥。
使用 DeepSeek 官方时，编辑 `saiku config path` 输出的文件，把 `model` 改成
`deepseek/deepseek-flash`，再用 `saiku auth set deepseek` 写入官方密钥。
其他供应商配置见 [PRODUCT_PLAN §9.2b](https://github.com/ProjectArcturius/saiku/blob/main/docs/PRODUCT_PLAN.md)。

`runtime install` 联网安装钉住的 DSH `0.2.1-alpha.2`（数百 MB）；它不随安装包分发。
默认关闭会话日志上传与个性化。升级程序不会覆盖已有配置；不要为升级使用 `config init --force`。

在你的项目目录打开终端，运行 `saiku --help`。交互式 TUI 请安装 `saikudeck`；
本仓的 `saiku` 负责派工与模型查询：

```text
saiku model recommend bulk
saiku run task.md --accept "cargo test" --detach
saiku watch <id> --attention
saiku report <id> --wire
```

选模型前先看 `saiku model recommend <场景>`；模型库是内嵌的，离线可用。

## Linux

从 1.2.0 起，Linux 资产由 GitHub Actions 的 release 工作流在容器里构建：Arch
x86_64 `.pkg.tar.zst`、Debian amd64 `.deb`，以及带源码 SHA256 的 AUR recipe
（`saiku-1.2.1-aur.tar.gz`）。CI 只构建并做 `--version` 冒烟检查，**不等于已在
独立 Arch/Debian 机器上完成安装验收**；手工复现与验收步骤见
[LINUX_RELEASE.md](https://github.com/ProjectArcturius/saiku/blob/main/docs/LINUX_RELEASE.md)。

Arch：`sudo pacman -U saiku-1.2.1-1-x86_64.pkg.tar.zst`（或使用 AUR recipe）；
Debian/Ubuntu：在满足 Node.js >=24 的系统里运行
`sudo apt install ./saiku_1.2.1-1_amd64.deb`。
deb 必须在 Debian 构建容器中生成，不要直接打包 Arch 的动态链接二进制。
CI 的 yml 与脚本在 `.github/workflows/`、`packaging/arch/ci-build.sh`。

## 排障与数据位置

```text
saiku config path
saiku runtime status
saiku auth ls
```

Windows：配置/密钥在 `%APPDATA%\saiku`，运行时/会话/运行记录在 `%LOCALAPPDATA%\saiku`。
Linux：配置在 `~/.config/saiku`，密钥/运行时/会话在 `~/.local/share/saiku`，遵守 XDG 环境变量。
缺运行时运行 `runtime install`；缺凭据运行 `auth set <provider>`；磁盘写满先腾空间。
每份交互会话目录只允许一个内核写入；启动时提示占用，先退出正在使用该目录的 Saiku。
