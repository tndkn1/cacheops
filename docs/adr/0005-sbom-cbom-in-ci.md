# 0005. SBOM と CBOM を CI で作る

- 状態: 採用
- 日付: 2026-12-26

## 背景

root で動くバイナリの部品と、Slack への https で使う暗号を、後から確かめられるようにしたい。conf-ops に同じ仕組みがある。

## 決定

- SBOM は cargo-cyclonedx、CBOM は手で書いた `scripts/cbom.py` で、CycloneDX 1.6 の JSON を CI のたびに作り、成果物に残す
- 暗号の使い方は conf-ops で確かめたものを引き継いだ。rustls・aws-lc-rs の版は同じ。rustls 0.23.49 の既定の暗号スイート・鍵交換・
  署名の一覧は、cacheops の依存の feature でソースを読み直して確かめた。reqwest と anthropic は使わないので載せない
- 暗号のクレートの版が、確かめた版と違えば CI を止める

## 検討した他の案

- 依存から暗号を自動で拾う道具: conf-ops で探して見つからなかった

## 結果

- 暗号のクレートを上げるときは、ソースで確かめて `scripts/cbom.py` を直す
- リリースの job を作るときは、SBOM と CBOM をリリースの成果物に添える
