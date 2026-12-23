#!/usr/bin/env bash
# 把 release 二进制打包为 PureShot.app 并生成 zip。
# 用法: macos-package.sh <binary> <output-dir> [version]
# 必须在 macOS 上执行（依赖 codesign / ditto）。
set -euo pipefail

BIN="${1:?usage: macos-package.sh <binary> <output-dir> [version]}"
OUT="${2:?usage: macos-package.sh <binary> <output-dir> [version]}"
VERSION="${3:-0.0.0}"

APP="$OUT/PureShot.app"
ZIP="$OUT/PureShot-macos.zip"

rm -rf "$APP" "$ZIP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN" "$APP/Contents/MacOS/PureShot"
chmod +x "$APP/Contents/MacOS/PureShot"

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key>
    <string>PureShot</string>
    <key>CFBundleDisplayName</key>
    <string>PureShot</string>
    <key>CFBundleIdentifier</key>
    <string>com.pureshot.macos</string>
    <key>CFBundleVersion</key>
    <string>${VERSION}</string>
    <key>CFBundleShortVersionString</key>
    <string>${VERSION}</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleExecutable</key>
    <string>PureShot</string>
    <key>CFBundleInfoDictionaryVersion</key>
    <string>6.0</string>
    <key>LSMinimumSystemVersion</key>
    <string>14.0</string>
    <key>LSUIElement</key>
    <true/>
    <key>NSHighResolutionCapable</key>
    <true/>
    <key>NSPrincipalClass</key>
    <string>NSApplication</string>
</dict>
</plist>
PLIST

# 本地测试用 ad-hoc 签名：TCC 需要一个稳定的应用身份，裸二进制直接从终端运行
# 会把屏幕录制权限记到终端上。
codesign --force --sign - --timestamp=none "$APP"
ditto -c -k --keepParent "$APP" "$ZIP"

echo "packaged: $ZIP"
