# 設計判断の記録 (ADR)

「なぜそうしたか」「何を採らなかったか」を 1 件 1 ファイルで残す。

## いつ書くか

依存・外部コマンドの追加や変更、検出の対象や「不要」の考え方、削除の手順と権限、状態 DB の形、秘密情報の扱い、
対応環境の範囲を変えるとき。ほかの案と比べて選んだとき。検討して採らなかった案も、状態を `不採用` にして残す。
判断を入れるコミットと同じコミットに入れる。

## 書き方

[template.md](template.md) を `NNNN-短い名前.md` (4 桁の連番) に写し、下の一覧に足す。状態は `提案` → `採用` か `不採用`。
採用したものは書き換えず、覆すときは元を `廃止 (NNNN で置き換え)` にして新しいものを足す。

## 一覧

| 番号 | 題 | 状態 |
|---|---|---|
| [0001](0001-rust-single-binary-ops-shape.md) | Rust の単一バイナリで、運用の形は conf-ops に合わせる | 採用 |
| [0002](0002-what-counts-as-unneeded.md) | 「不要」は、場所・更新の有無・参照の有無で決める | 採用 |
| [0003](0003-approve-on-cli-by-number.md) | 削除は番号で承認する CLI で行い、毎日の検出には消す権限を与えない | 採用 |
| [0004](0004-openat2-fd-based-deletion.md) | 計測と削除は openat2 で開いた fd を起点に行う | 採用 |
| [0005](0005-sbom-cbom-in-ci.md) | SBOM と CBOM を CI で作る | 採用 |
| [0006](0006-slack-button-deletion.md) | Slack のボタンから削除する | 不採用 |
| [0007](0007-jiff-instead-of-chrono.md) | 日時は chrono をやめて jiff で扱う | 採用 |
| [0008](0008-serde-saphyr-instead-of-serde-yaml.md) | 設定の YAML は serde_yaml をやめて serde-saphyr で読む | 採用 |
| [0009](0009-config-errors-omit-input.md) | 設定のエラーには、入力の値もキーも出さない | 採用 |
| [0010](0010-no-restrict-suid-sgid.md) | systemd のユニットに RestrictSUIDSGID を付けない (openat2 が塞がれる) | 採用 |
| [0011](0011-public-release.md) | MIT OR Apache-2.0 で公開し、タグからバイナリのリリースを作る | 採用 |
| [0012](0012-verified-rustup-init.md) | 配布物のビルドでは、版を固定した rustup-init を sha256 で確かめて入れる | 採用 |
| [0013](0013-immutable-releases.md) | 公開したリリースは、成果物もタグも変えられないようにする | 採用 |
| [0014](0014-weekly-audit.md) | 依存の脆弱性検査を、変更がなくても週 1 回行う | 採用 |
