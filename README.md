# cacheops

*A Linux tool that finds unneeded caches, build artifacts and old logs, proposes their removal on Slack, and deletes only what you
approve by number. Documentation, CLI output and notifications are in Japanese.*

サーバに残っている不要なキャッシュ・生成物・古いログを毎日見つけて、**Slack に削除を提案する**ツール。
消すのは、人がサーバで番号を指定して承認したものだけ。Rust の単一バイナリで、
systemd の timer から毎日動く。

```
[本番] 削除の提案 web-01 2026-12-26
提案 3 件・計 4.8GB
💾 `/` 使用 64% (空き 80.7GB)
🟢 作り直せるもの
#1  2.9GB  Docker のビルドキャッシュ  🆕
      30 日以上使っていない 34 件。次のビルドが遅くなる
内容の確認: sudo cacheops clean 1
🟡 中身を確かめてから消すもの
#2  1.9GB  systemd のログ (journal)  🆕
...
```

## 何を提案するか

| 範囲 (`scan.disable` の名前) | 対象 | 条件 (既定) | 区分 |
|---|---|---|---|
| `packages` | apt / dnf の取得済みパッケージ | 100M 以上 | 🟢 |
| `user-cache` | npm・pip・uv・yarn・composer・cargo registry・Go・Gradle・NuGet・Playwright・Hugging Face (hub) | 30 日更新がない、または 1G 以上 | 🟢 |
| | そのほかの `~/.cache/*` | 30 日更新がない | 🟡 |
| `dev` | Rust の `target/`、`node_modules/`、`__pycache__`、CACHEDIR.TAG の付いたキャッシュ | プロジェクトに 30 日更新がない | 🟢 |
| `docker` | ビルドキャッシュ | 30 日使っていない | 🟢 |
| | コンテナのないイメージ | 手元に置いてから 30 日 | 🟡 |
| `journal` | systemd のログ | 1G を超えた分 | 🟡 |
| `logs` | `/var/log` のローテーション済みのログ (`audit/` を除く) | 90 日 | 🟡 |
| `tmp` | `/tmp`・`/var/tmp` | 10 日使われていない | 🟡 |
| `crash` | クラッシュダンプ | 14 日 | 🟡 |

どれも 100M (`scan.min_size`) 未満は出さない。🟢 は取り直しか作り直しができるもの、🟡 は元に戻せないものを含みうるもの。

**提案しないもの**: Docker のボリューム / systemd のユニット・cron・`/usr/local/bin` などのリンクから参照されているプロジェクトの生成物 /
仮想環境 (venv) / 中に別のファイルシステムがマウントされているもの / ソケットを含むもの / `~/.cache/huggingface/token`

## 消すときの安全策

1. `clean` は既定で表示だけ。`--execute` を付けたときだけ消す
2. 状態 DB には消し方を入れていない。消す直前に検出し直し、まだ候補のものだけを消す
3. 使用中 (プロセスが開いている・そこで動いている) のものは消さない。確かめられなければ消さない
4. シンボリックリンクとマウントの境界を越えない。検出したものとの同一性 (inode) も確かめる
5. 毎日のサービスには、ファイルを消す権限を与えていない (読み取り専用のファイルシステムと `CAP_DAC_READ_SEARCH` だけ)

残る注意: 参照の確認は、systemd・cron・リンクに**プロジェクトのパスが書かれている**ものだけが対象。手で起動するバイナリや、
変数で組み立てたパスは分からない。

## インストール

Linux 5.6 以上 (openat2 を使う)、systemd、x86_64 か aarch64。openat2 を塞ぐ seccomp (systemd の `RestrictSUIDSGID=yes` など) の下では動かない (ADR 0010)。

### バイナリを使う

glibc 2.34 以上 (RHEL 9・Debian 12・Ubuntu 22.04 以降)。[Releases](https://github.com/tndkn1/cacheops/releases) から、使う環境の
`cacheops-v*.tar.gz` と `SHA256SUMS` を取り、root で入れる前に確かめる。

```sh
sha256sum --check --ignore-missing SHA256SUMS
gh attestation verify cacheops-v*.tar.gz --repo tndkn1/cacheops   # このリポジトリの CI で作られたものか
tar -xzf cacheops-v*.tar.gz && cd cacheops-v*/
sudo ./install.sh ./cacheops               # 再実行で更新。設定は残す
```

### ソースからビルドする

Rust 1.94.1 以上と C コンパイラ・cmake が要る。

```sh
cargo build --release --locked
sudo ./install.sh                          # 再実行で更新。設定は残す
```

### 設定して動かす

```sh
sudoedit /etc/cacheops/secrets.env         # SLACK_WEBHOOK_URL=https://hooks.slack.com/services/...
sudo cacheops check                        # 調べて表示するだけ
sudo cacheops test-notify                  # Slack に届くか
sudo cacheops run --dry-run                # 送らずに内容 (Slack の JSON) を表示
sudo systemctl enable --now cacheops.timer # 毎日 08:30
```

Webhook は Slack の App の設定の「Incoming Webhooks」で作る。

## 使い方

```sh
sudo cacheops list                         # 提案の一覧
sudo cacheops clean 1 3                    # 何を消すかを表示 (消さない)
sudo cacheops clean 1 3 --execute          # 消す
sudo cacheops keep 4 --until 2027-03-31 --reason "移行まで残す"   # 知らせない・消せない
sudo cacheops keep 4 --clear
sudo cacheops history                      # 直近の実行と、誰がいつ何を消したか
```

- 片付いていないものは 7 日ごとに催促し、片付いたら報告する。ディスクの使用率が 85% 以上のときだけメンションする
- 設定は [config/cacheops.example.yaml](config/cacheops.example.yaml)。ずっと残すものは `scan.exclude` に書く
- 終了コード: `0` 正常 / `1` 通知を送れなかった (次回また送る)・消せなかったものがある / `2` 実行の失敗 / `3` 調べられなかった範囲がある
- sudo なしの `check` は、読めない場所を警告に出して残りを調べる

## 開発

`cargo test`・`cargo clippy --all-targets -- -D warnings`・`cargo fmt --check`。設計の判断は [docs/adr](docs/adr/README.md)。
CI で SBOM と CBOM (CycloneDX 1.6) を作り、成果物に残す。
依存の脆弱性検査 (`cargo audit`) は、変更のときに加えて週 1 回行う (ADR 0014)。

リリースは、`Cargo.toml` の版と [CHANGELOG.md](CHANGELOG.md) を直して `main` に入れ、`v<版>` のタグを打つ。CI が下書きを作るので、
中身を確かめて公開する (ADR 0011)。

脆弱性は公開の Issue に書かず、[SECURITY.md](SECURITY.md) の方法で知らせてほしい。

## ライセンス

[MIT](LICENSE-MIT) か [Apache-2.0](LICENSE-APACHE) のどちらかを選べる。
