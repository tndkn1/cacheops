#!/bin/sh
# cacheops をこのホストに入れる (再実行で更新。設定は残す)。先に cargo build --release --locked でビルドしておく。
#   sudo ./install.sh [ビルド済みのバイナリ]
set -eu
cd "$(dirname "$0")"
bin=${1:-target/release/cacheops}

[ "$(id -u)" = 0 ] || { echo "root で実行する (sudo ./install.sh)" >&2; exit 1; }
[ -f "$bin" ] || { echo "$bin がない。先に cargo build --release --locked を実行する" >&2; exit 1; }

install -d -o root -g root -m 0755 /opt/cacheops /etc/cacheops
install -d -o root -g root -m 0700 /var/lib/cacheops
install -o root -g root -m 0755 "$bin" /opt/cacheops/cacheops
install -o root -g root -m 0644 README.md /opt/cacheops/README.md
install -d /usr/local/bin
ln -sfn /opt/cacheops/cacheops /usr/local/bin/cacheops

[ -e /etc/cacheops/config.yaml ] ||
  install -o root -g root -m 0644 config/cacheops.example.yaml /etc/cacheops/config.yaml
if [ ! -e /etc/cacheops/secrets.env ]; then
  (umask 077 && printf '# Slack Incoming Webhook\nSLACK_WEBHOOK_URL=\n' > /etc/cacheops/secrets.env)
fi
chown root:root /etc/cacheops/secrets.env
chmod 0600 /etc/cacheops/secrets.env

/opt/cacheops/cacheops --version
if [ -d /run/systemd/system ]; then
  install -o root -g root -m 0644 systemd/cacheops.service systemd/cacheops.timer /etc/systemd/system/
  systemctl daemon-reload
fi
cat <<'MSG'

次の手順:
  sudoedit /etc/cacheops/secrets.env      # SLACK_WEBHOOK_URL=https://hooks.slack.com/services/...
  sudoedit /etc/cacheops/config.yaml      # 対象としきい値
  sudo cacheops check                     # 調べて表示するだけ
  sudo cacheops test-notify               # Slack に届くか
  sudo systemctl enable --now cacheops.timer   # 毎日 08:30
MSG
