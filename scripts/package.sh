#!/bin/sh
# 配布用の tar.gz を dist/ に作る。先に cargo build --release --locked --target <target> でビルドしておく (ADR 0011)
#   scripts/package.sh <target>
set -eu
cd "$(dirname "$0")/.."
target=${1:?"使い方: scripts/package.sh <target>"}
bin=target/$target/release/cacheops
version=$("$bin" --version | cut -d' ' -f2)
name=cacheops-v$version-$target

rm -rf "dist/$name"
mkdir -p "dist/$name/config" "dist/$name/systemd"
install -m 0755 "$bin" install.sh "dist/$name/"
install -m 0644 README.md CHANGELOG.md SECURITY.md LICENSE-MIT LICENSE-APACHE "dist/$name/"
install -m 0644 config/cacheops.example.yaml "dist/$name/config/"
install -m 0644 systemd/cacheops.service systemd/cacheops.timer "dist/$name/systemd/"
python3 -I scripts/licenses.py --target "$target" -o "dist/$name/THIRD-PARTY-LICENSES.txt"

# 同じコミットからは同じ並び・時刻・所有者になるようにする。
# パイプでつなぐと tar の失敗が見えないので、1 つずつ実行し、最後まで成功したときだけ配布物の名前にする
rm -f "dist/$name.tar.gz"
tar --sort=name --owner=0 --group=0 --numeric-owner --mtime="@${SOURCE_DATE_EPOCH:-0}" \
  -C dist -cf "dist/$name.tar" "$name"
gzip -n < "dist/$name.tar" > "dist/$name.tar.gz.tmp"
mv "dist/$name.tar.gz.tmp" "dist/$name.tar.gz"
rm -rf "dist/$name" "dist/$name.tar"
echo "dist/$name.tar.gz"
