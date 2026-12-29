# cacheops

不要なキャッシュなどを見つけて Slack に削除を提案し、番号で承認されたものだけを消す Rust の単一バイナリ。
運用の形は ../conf-ops に合わせている。

- テスト: `cargo test` (127.0.0.1 の偽の Slack に送る。外へは接続しない)。ctime は過去にできないので、試験では `now` を進める
- `cargo clippy --all-targets -- -D warnings` と `cargo fmt --check` を通す
- 検出 (`src/scan.rs`) は読むだけ。消すのは `pipeline::clean` だけで、必ず検出し直してから消す。状態 DB に消し方を入れない
- 利用者が書き換えられる場所を root で扱う。読むのも消すのも `src/fsx.rs` の fd を起点にした関数を使い、`std::fs::remove_*` を使わない
- 検出の対象を足すときは、使用中のもの・認証情報・手で入れたものが混ざらないかを確かめ、「提案しない」側の試験も足す。README の表も直す
- 設定は `deny_unknown_fields`。項目を足したら `config/cacheops.example.yaml` にも既定値で書く (試験で一致を確かめている)
- 設定のエラーに入力の値やキーを出さない (ADR 0009)。検証を足したら `tests/cli.rs` に例を足す
- 暗号のクレート (`scripts/cbom.py` の `VERIFIED`) を上げたら、ソースで確かめて表と版を同じコミットで直す (ADR 0005)
- 設計上の判断は `docs/adr/` に ADR を同じコミットで足す。書き方は `docs/adr/README.md`。採用済みの ADR は書き換えない
