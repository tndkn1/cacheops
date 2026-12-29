# 0010. systemd のユニットに RestrictSUIDSGID を付けない (openat2 が塞がれる)

- 状態: 採用
- 日付: 2026-12-28

## 背景

最初の本番 (カーネル 6 系) で、ファイルを調べる場所のすべてに「openat2 が使えない (Linux 5.6 以上が要る)」と
出た。Slack には先頭の 10 件しか出ないので、apt・npm などの 10 か所に見えたが、実際は /tmp・/var/log・journal なども含め、
docker 以外の範囲を何も調べられていなかった。

原因はユニットの `RestrictSUIDSGID=true`。systemd はこの設定で openat2 を、引数 (struct open_how) を調べられないという理由で
丸ごと ENOSYS にする (systemd の `src/shared/seccomp-util.c` の `seccomp_restrict_sxid()`)。open / openat に戻させるための
ENOSYS だが、cacheops は ADR 0004 で openat2 以外に切り替えないと決めているので、すべて失敗する。
試験と CI の smoke は systemd の外で動かすので、気づけなかった。

## 決定

- 同梱のユニットから `RestrictSUIDSGID` を外す。付けていないことを試験で確かめる (`fsx::tests::shipped_unit_does_not_block_openat2`)
- 検出の最初に openat2 を 1 回試し、ENOSYS なら理由 (カーネルが古いのか、seccomp で塞がれているのか) を警告 1 件にまとめ、
  ファイルの範囲を飛ばす。飛ばした範囲は done に入れない (片付いたと扱わない)
- Slack の警告が 10 件を超えたら、残りの件数を出す

## 検討した他の案

- openat2 が ENOSYS なら openat に切り替える: ADR 0004 で採らなかった案。すり替えに弱くなる
- `SystemCallFilter=` で openat2 を許す: RestrictSUIDSGID の規則が先に ENOSYS を返すので効かない
- RestrictSUIDSGID の代わりに書ける場所を nosuid でマウントする: systemd のユニットだけでは /var/lib/cacheops に nosuid を
  付けられない。書ける場所は root だけが入れる 0700 のディレクトリで、NoNewPrivileges も付けているので、残る危険は小さい

## 結果

- ユニットを入れ直さないと直らない (`sudo ./install.sh` が /etc/systemd/system に写して daemon-reload する)
- ユニットに seccomp 系の設定を足すときは、systemd の中で `cacheops check` を動かして警告が出ないことを確かめる
