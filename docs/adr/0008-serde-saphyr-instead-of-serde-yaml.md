# 0008. 設定の YAML は serde_yaml をやめて serde-saphyr で読む

- 状態: 採用
- 日付: 2026-12-26

## 背景

serde_yaml は非推奨で、中で使う unsafe-libyaml も保守終了 (RUSTSEC-2024-0449)。C から機械で変換した unsafe な Rust で、
不具合が見つかっても直されない。root で設定を読むのに使っている。0001 で挙げた依存のうち、serde_yaml をこの決定で置き換える。

## 決定

- serde-saphyr を、読み取りの feature (`deserialize`) だけで使う
- 版は 3.1.0 に固定する。判断の日の最新は前日に出た 3.2.0 だったので、公開から日のたった版を選んだ
- 読み方が変わらないかを 17 通りの設定で前後を比べ、大事なものを試験 (`yaml_reading_is_stable`) に残した

## 検討した他の案

- serde_yaml_ng: 同じ unsafe-libyaml を使うので、警告も問題も残る
- serde_norway: unsafe-libyaml のフォークを使い、C から変換したコードである点が同じ
- 設定を TOML に替える: 広く使われているが、conf-ops・cbomops と設定の形式が分かれる

## 結果

- 値が空の項目 (`scan:` だけの行) と `host_label: null` はエラーになる。前は既定値か文字列の "null" として読んでいた。設定の例に書いた
- `yes` を true として読む。前はエラーだった
- 間接の依存は増える (文字コードの変換・エラーの表示など)
- conf-ops・cbomops は serde_yaml のままで、別に対応する
