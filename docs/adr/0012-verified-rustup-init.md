# 0012. 配布物のビルドでは、版を固定した rustup-init を sha256 で確かめて入れる

- 状態: 採用
- 日付: 2026-12-29

## 背景

配布物は AlmaLinux 9 のコンテナでビルドする (0011)。このイメージには rustup がなく、`dtolnay/rust-toolchain` は rustup がないと
`https://sh.rustup.rs` のスクリプトを確かめずに実行する。Action を SHA で固定しても、このスクリプトは固定されない。
差し替えられても、できたバイナリには正しい来歴の証明が付いてしまう。

## 決定

- `release.yml` で、版を固定した `rustup-init` をアーキテクチャごとに取り、`release.yml` に書いた sha256 と合うときだけ実行する
- rustup が見えなければ、`rust-toolchain` を呼ぶ前に止める

## 検討した他の案

- `sh.rustup.rs` のまま使う: 取ってくるものを確かめられない
- 取るたびに、同じ場所にある `.sha256` と比べる: 両方が差し替えられると気づけない
- AlmaLinux の rust のパッケージを使う: 版がディストリビューション次第になり、`rust-version` を満たす保証がない

## 結果

- rustup の版を上げるときは、`release.yml` の版と 2 つの sha256 を一緒に直す
- ツールチェーンは stable のままで、版は固定していない。その中身は rustup が配布元のマニフェストの sha256 で確かめる
- `ci.yml` は、rustup が入っている GitHub のランナーで動くので変えない
