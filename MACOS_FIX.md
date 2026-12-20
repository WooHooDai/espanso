# macOS 修复分支维护说明

本仓库是 [espanso](https://github.com/espanso/espanso) 的个人 fork（`origin` = `WooHooDai/espanso`，`upstream` = 官方仓库）。
`fix/macos-stale-daemon-autostart` 分支在 tag `v2.4.1` 之上维护 macOS 的两项修复，并记录后续跟进上游新版本的打补丁、构建与安装流程。

## 修复的两个问题

1. **注销/重登后打开 Espanso 就“未响应”、扩展不工作**
   macOS 注销后，旧登录会话的 `espanso daemon` / `worker` 不会退出（上游 issue #1492），仍占着 `~/Library/Caches/espanso/espanso-daemon.lock`。新登录时 launcher 的 `acquire_daemon_lock()` 失败，走 `show_already_running_warning()`：弹出 “already running” 窗口并在主线程 `child.wait()` 死等，几秒后系统标记“未响应”；同时旧 worker 已脱离当前会话，状态栏无图标、扩展不生效。
2. **无法开机自启动**
   `espanso service register` 原来使用 `launchctl unload -w` / `load -w`，`-w` 会把 “Disabled” 覆盖持久写入 launchd 数据库（`launchctl print-disabled gui/<uid>` 显示 disabled）。一旦后续 load 失败或被关闭过一次，登录时 launchd 就会直接跳过 LaunchAgent，且没有任何代码路径会重新启用它。

## 分支与提交

| 分支 | 用途 |
| --- | --- |
| `dev` | 与上游 `upstream/dev` 同步的干净分支，不放修复 |
| `fix/macos-stale-daemon-autostart` | 基于 tag `v2.4.1` 的修复分支 |

修复分支的提交（`v2.4.1..HEAD`）：

1. `fix(macos): 接管注销重登后残留的 daemon 锁，修复打开即卡死` — `espanso/src/lock.rs`、`espanso/src/cli/daemon/mod.rs`
   - 锁文件写入持有者 PID（打开时不再 truncate）；新增 `take_over_daemon_lock()`：先 IPC 让旧 daemon 优雅退出并等锁释放，超时后校验 PID 确为 espanso 进程再 `SIGTERM`/`SIGKILL` 并清理陈旧锁；daemon 改用统一接管函数。
2. `fix(macos): 已运行提示窗口等待改为主线程事件循环，避免未响应` — `espanso/src/cli/launcher/util.rs`、`espanso-mac-utils/src/native.mm`
   - macOS 上 `show_already_running_warning()` 不再主线程 `child.wait()`，改为后台线程等待 + 主线程跑 `NSApp` 事件循环；事件循环退出时投递空事件确保唤醒。
3. `fix(macos): launcher 接管残留 daemon 锁并修复开机自启动注册` — `espanso/src/cli/launcher/mod.rs`、`espanso/src/cli/service/macos.rs`、`espanso/src/cli/service/mod.rs`
   - launcher 开头锁被占时调用 `take_over_daemon_lock()` 接管；启动时若 LaunchAgent 被 launchd 禁用则自动 `launchctl enable` 自愈。
   - `register()` 改为 `bootout` → `launchctl enable` → `bootstrap`（带重试）→ 失败回退不带 `-w` 的 `load`；`unregister()` 改用 `bootout`。
4. `docs(macos): 补充 fork 维护与打补丁构建说明` — 本文件、`scripts/macos-fix/build-install.sh`
5. `chore(version): espanso 版本号对齐 v2.4.1 标签` — `espanso/Cargo.toml`、`Cargo.lock`

## 上游发新版本后：把修复搬到新版本（打补丁）

先看上游改了什么、是否已经修掉这两件事：

```bash
cd ~/Code/espanso
git fetch upstream --tags
git log --oneline v2.4.1..<新tag> -- espanso/src/cli/launcher espanso/src/cli/service espanso/src/lock.rs espanso-mac-utils
```

把修复分支 rebase 到新 tag（推荐，历史保持线性）：

```bash
git rebase --onto <新tag> v2.4.1 fix/macos-stale-daemon-autostart
# 有冲突：改完后 git add <file> && git rebase --continue
git push --force-with-lease origin fix/macos-stale-daemon-autostart
```

若上游已修掉其中某个问题，可在 rebase 时用 `git rebase -i` 丢掉对应提交，只保留剩余修复。

同步 `dev` 分支：

```bash
git checkout dev && git merge --ff-only upstream/dev && git push origin dev
```

只导出/应用补丁（例如给别的源码树或提 PR 用）：

```bash
# 汇总成一个补丁（源码部分）
git diff v2.4.1..fix/macos-stale-daemon-autostart -- espanso espanso-mac-utils > macos-fix.patch
git apply --check macos-fix.patch    # 在目标源码树（对应 tag）上校验
git apply macos-fix.patch

# 或按提交导出 / 应用
git format-patch v2.4.1..fix/macos-stale-daemon-autostart -o patches/
git am patches/*.patch
```

## 编译与安装

前置：macOS（Apple Silicon）、Rust 工具链（`~/.cargo/bin`）、Xcode Command Line Tools。

```bash
cd ~/Code/espanso
git checkout fix/macos-stale-daemon-autostart
bash scripts/macos-fix/build-install.sh            # 只构建：产物 target/mac/Espanso.app 与 target/mac/Espanso-<version>-fixed.zip
bash scripts/macos-fix/build-install.sh --install  # 构建并替换 /Applications/Espanso.app（自动备份旧 App、注册 LaunchAgent）
```

脚本做的事（等价于官方 CI 的 macOS 构建流程）：

1. `WX_WIDGETS_BUILD_OUT_DIR=/tmp/espanso-wx-build cargo build -p espanso --release --no-default-features --features native-tls,modulo`
   - wxWidgets 3.1.5 由 `espanso-modulo/build.rs` 自动下载并 configure/make（首次约 2~3 分钟，之后复用）。
   - `WX_WIDGETS_BUILD_OUT_DIR` **不能含空格**（含空格的目录会让 autotools 生成的 Makefile 失败），脚本里默认 `/tmp/espanso-wx-build` 并会自动回退。
2. `bash ./scripts/create_bundle.sh target/release/espanso` 生成 `target/mac/Espanso.app`（Info.plist 版本取自 `espanso/Cargo.toml`）。
3. `codesign --force --deep --sign - target/mac/Espanso.app`：本机没有 Developer ID 证书，用 ad-hoc 签名。
4. `ditto -c -k --keepParent` 打成 zip。
5. `--install` 时：`launchctl bootout` + 杀掉旧进程 → 旧 App 备份到 `target/mac/Espanso-backup-<时间>.zip` → 替换 `/Applications/Espanso.app` → 执行 `espanso service register`。

### 安装后必须重新授权“辅助功能”

ad-hoc 签名每次重新编译 cdhash 都会变化，原来的“辅助功能”授权对不上新二进制。安装后：

1. 屏幕上会弹出 Espanso 向导的 Enable accessibility 页面（没有就手动 `open -a /Applications/Espanso.app` 触发）；
2. 点 **Enable accessibility** → 系统设置 → 隐私与安全性 → 辅助功能 → 把 **Espanso** 关掉再打开（若无效：选中按 “−” 删除，再按 “+” 添加 `/Applications/Espanso.app`）；
3. 回到向导点完成，daemon/worker 会自动拉起。

## 回滚

把 `target/mac/Espanso-backup-<时间>.zip` 解压覆盖回 `/Applications/Espanso.app`，再执行 `espanso service register` 即可。