#!/usr/bin/env bash
# Regenerates the tiny signed test APKs in this folder. They contain no code;
# they exist so the APK parser, signer-certificate pinning, ABI checks and
# split installs can be tested against real aapt2/apksigner output.
#
# Needs Android build-tools (aapt2, zipalign, apksigner), platforms/android-35
# and a JDK (keytool). The signing key is a throwaway TEST key.
set -euo pipefail
cd "$(dirname "$0")"
SDK="${ANDROID_HOME:-${LOCALAPPDATA:-$HOME}/Android/Sdk}"
BT="$(ls -d "$SDK"/build-tools/* | sort -V | tail -1)"
JAR="$SDK/platforms/android-35/android.jar"
ext=""; [ -f "$BT/aapt2.exe" ] && ext=".exe"
bat=""; [ -f "$BT/apksigner.bat" ] && bat=".bat"
AAPT2="$BT/aapt2$ext"; ZIPALIGN="$BT/zipalign$ext"; APKSIGNER="$BT/apksigner$bat"
# Relative on purpose: native Windows tools cannot see MSYS /tmp paths.
W=".build"; rm -rf "$W"; mkdir -p "$W"; trap 'rm -rf "$W"' EXIT

if [ ! -f test-key.jks ]; then
  keytool -genkeypair -keystore test-key.jks -storepass droidstate -keypass droidstate \
    -alias test -keyalg RSA -keysize 2048 -validity 36500 \
    -dname "CN=droidstate test key, O=droidstate tests" >/dev/null 2>&1
fi

sign() { # in out
  "$ZIPALIGN" -f -p 4 "$1" "$W/aligned.apk"
  "$APKSIGNER" sign --ks test-key.jks --ks-pass pass:droidstate --key-pass pass:droidstate \
    --v1-signing-enabled false --v2-signing-enabled true --v3-signing-enabled true \
    --out "$2" "$W/aligned.apk"
}

# manifest package min_sdk extra_xml
manifest() {
  cat > "$W/AndroidManifest.xml" <<XML
<?xml version="1.0" encoding="utf-8"?>
<manifest xmlns:android="http://schemas.android.com/apk/res/android"
    package="$1" android:versionCode="7" android:versionName="1.2.3">
    <uses-sdk android:minSdkVersion="$2" android:targetSdkVersion="35" />
    <uses-permission android:name="android.permission.CAMERA" />
    $3
    <application android:hasCode="false" android:label="droidstate fixture" />
</manifest>
XML
}

res() {
  rm -rf "$W/res" "$W/flat"; mkdir -p "$W/res/values" "$W/res/values-xxhdpi" "$W/flat"
  echo '<resources><string name="hello">hello</string></resources>' > "$W/res/values/strings.xml"
  echo '<resources><string name="hello">hello xxhdpi</string></resources>' > "$W/res/values-xxhdpi/strings.xml"
  "$AAPT2" compile --dir "$W/res" -o "$W/flat/"
}

link() { # out [extra aapt2 args...]
  local out="$1"; shift
  "$AAPT2" link -I "$JAR" --manifest "$W/AndroidManifest.xml" -o "$out" "$W"/flat/*.flat "$@"
}

res

# 1. Plain APK, no native code: installs anywhere with SDK >= 24.
manifest dev.droidstate.fixture.plain 24 \
  '<uses-feature android:name="android.hardware.camera" android:required="false" />'
link "$W/plain.apk"
sign "$W/plain.apk" plain.apk

# 2. RISC-V-only native library and a hard NFC requirement: x86 and ARM
#    devices (and emulators, which also translate ARM code) must be refused
#    before anything is installed.
manifest dev.droidstate.fixture.native 26 \
  '<uses-feature android:name="android.hardware.nfc" android:required="true" />'
link "$W/native.apk"
PY=python3; command -v python3 >/dev/null && python3 -c 1 2>/dev/null || PY=python
"$PY" -c 'import sys, zipfile
with zipfile.ZipFile(sys.argv[1], "a", zipfile.ZIP_STORED) as z:
    z.writestr("lib/riscv64/libfixture.so", b"\x7fELF fake")' "$W/native.apk"
sign "$W/native.apk" native-riscv64.apk

# 3. Needs a future SDK: must be refused on today's devices.
manifest dev.droidstate.fixture.future 99 ''
link "$W/future.apk"
sign "$W/future.apk" future.apk

# 4. Base + density split, installed together through a package session.
manifest dev.droidstate.fixture.split 24 ''
sep=":"; [ -n "$ext" ] && sep=";"
link "$W/split.apk" --split "$W/split_xxhdpi.apk${sep}xxhdpi"
sign "$W/split.apk" split-base.apk
sign "$W/split_xxhdpi.apk" split-xxhdpi.apk

rm -f ./*.idsig
"$APKSIGNER" verify --print-certs plain.apk | grep -i "SHA-256" | tee cert-sha256.txt
