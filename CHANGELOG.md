# 変更履歴

版の付け方は [Semantic Versioning](https://semver.org/lang/ja/)。1.0.0 までは、設定やコマンドの互換性を壊すことがある。

## [0.1.0] - 2026-12-29

最初の公開リリース。

- 不要なキャッシュ・生成物・古いログ・使われていない Docker イメージなどを見つけ、Slack に削除を提案する
- 番号で承認したものだけを、検出し直してから消す (`clean --execute`)
- Linux の x86_64 と aarch64 のバイナリ、SBOM、CBOM を配る
