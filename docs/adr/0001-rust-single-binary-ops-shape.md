# 0001. Rust の単一バイナリで、運用の形は conf-ops に合わせる

- 状態: 採用
- 日付: 2026-12-26

## 背景

同じホストで conf-ops・cbomops が、毎日調べて Slack に知らせる形で動いている。

## 決定

- Rust の単一バイナリを systemd timer で毎日動かし、Slack の Incoming Webhook に送る。sqlite の状態 DB で、新規・催促・解消を分ける
- 依存は conf-ops と同じもの (anyhow・chrono・clap・log・rusqlite・serde・serde_json・serde_yaml・ureq) と、rustix (理由は 0004)
- 外部コマンドは docker・apt-get・dnf・journalctl。決まった PATH・最小の環境変数・時間の上限で動かす。docker はそのため既定のソケットだけを見る
- 受容リストのファイルは作らず、`keep <番号>` で状態 DB に期限と理由を持つ。提案に番号があり、番号で操作するほうが一貫するため

## 検討した他の案

- シェルスクリプト + cron: 小さく始められるが、削除の安全策 (0004) と通知の状態を持てない
- 複数のホストを集める中央のサーバ: いま要らない。ホスト名を通知に載せれば足りる
- conf-ops と共通のクレートに分ける: 3 つのリポジトリの版を揃える手間が増える。共通の部分は小さいので写した

## 結果

- 共通の部分 (通知・時刻など) の不具合は、それぞれのリポジトリで直す
- ホストごとに入れる。調べるのは /etc/passwd にある利用者だけで、LDAP などの利用者は `scan.homes` に書く
