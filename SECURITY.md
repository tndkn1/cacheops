# セキュリティ

cacheops は root で動き、ファイルを消すことがある。脆弱性の報告を歓迎する。

## 報告のしかた

公開の Issue には書かず、GitHub の [Report a vulnerability](https://github.com/tndkn1/cacheops/security/advisories/new) から
非公開で知らせてほしい。再現の手順・版 (`cacheops --version`)・OS とカーネルの版があると助かる。
Webhook の URL などの秘密は載せない。

個人で保守しているので、返事や修正の期限は約束できない。

## 直す対象

最新のリリースだけ。

## 特に知りたいもの

- 候補ではないもの、使用中のもの、範囲の外のものが消える
- 一般の利用者が、リンクやファイルの差し替えで root の cacheops に別のものを読ませたり消させたりできる
- 秘密 (Webhook の URL など) がログ・通知・エラーに出る
