#!/usr/bin/env bash
# 构建 macOS 修复版 Espanso.app（可选安装到 /Applications）
#
# 用法:
#   bash scripts/macos-fix/build-install.sh            # 只构建
#   bash scripts/macos-fix/build-install.sh --install  # 构建并替换 /Applications/Espanso.app

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$REPO_ROOT"

INSTALL=0
for arg in "$@"; do
  case "$arg" in
    --install) INSTALL=1 ;;
    -h|--help)
      sed -n '2,6p' "$0"
      exit 0
      ;;
    *)
      echo "unknown option: $arg" >&2
      exit 2
      ;;
  esac
done

export PATH="$HOME/.cargo/bin:$PATH"

# espanso-modulo/build.rs 用 wxWidgets 的 autotools 构建，路径含空格会让 make 失败
WX_BUILD_DIR="${WX_WIDGETS_BUILD_OUT_DIR:-/tmp/espanso-wx-build}"
case "$WX_BUILD_DIR" in
  *" "*)
    echo "WX_WIDGETS_BUILD_OUT_DIR 含空格，改为 /tmp/espanso-wx-build"
    WX_BUILD_DIR=/tmp/espanso-wx-build
    ;;
esac
export WX_WIDGETS_BUILD_OUT_DIR="$WX_BUILD_DIR"
mkdir -p "$WX_WIDGETS_BUILD_OUT_DIR"

TARGET_DIR="$REPO_ROOT/target"

echo "==> 编译 espanso (release, native-tls + modulo)"
cargo build -p espanso --release --no-default-features --features native-tls,modulo --target-dir "$TARGET_DIR"

VERSION="$(awk -F '"' '/^version/ { print $2; exit }' espanso/Cargo.toml)"
echo "==> 生成 Espanso.app (version $VERSION)"
bash ./scripts/create_bundle.sh "$TARGET_DIR/release/espanso"

echo "==> ad-hoc 签名"
codesign --force --deep --sign - target/mac/Espanso.app
codesign --verify --deep --strict target/mac/Espanso.app

ZIP_PATH="$TARGET_DIR/mac/Espanso-${VERSION}-fixed.zip"
rm -f "$ZIP_PATH"
ditto -c -k --keepParent target/mac/Espanso.app "$ZIP_PATH"

echo "==> 构建完成"
echo "    App: $REPO_ROOT/target/mac/Espanso.app"
echo "    Zip: $ZIP_PATH"

if [[ "$INSTALL" -ne 1 ]]; then
  echo
  echo "未安装。加 --install 可替换 /Applications/Espanso.app（会自动备份旧版本并注册 LaunchAgent）。"
  exit 0
fi

APP_DST="/Applications/Espanso.app"
UID_NUM="$(id -u)"

echo "==> 停止旧实例"
launchctl bootout "gui/${UID_NUM}/com.federicoterzi.espanso" 2>/dev/null || true
pkill -f "/Applications/Espanso.app/Contents/MacOS/espanso" 2>/dev/null || true
sleep 1

if [[ -d "$APP_DST" ]]; then
  BACKUP_ZIP="$TARGET_DIR/mac/Espanso-backup-$(date +%Y%m%d-%H%M%S).zip"
  ditto -c -k --keepParent "$APP_DST" "$BACKUP_ZIP"
  echo "==> 已备份原 App 到 $BACKUP_ZIP"
fi

rm -rf "$APP_DST"
ditto target/mac/Espanso.app "$APP_DST"

echo "==> 注册 LaunchAgent（开机自启动）"
"$APP_DST/Contents/MacOS/espanso" service register || true

echo
echo "==> 已安装到 $APP_DST"
echo "提醒：本地 ad-hoc 签名每次重新编译都会变化，macOS 需要重新授权一次“辅助功能”："
echo "   系统设置 → 隐私与安全性 → 辅助功能 → 把 Espanso 关掉再打开（或删除后重新添加 $APP_DST）"