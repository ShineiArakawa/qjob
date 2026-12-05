# コマンドライン

[ドキュメントの目次](index.ja.md) · English: [cli.md](cli.md)

このページでは、すべての利用者が使うコマンドを説明します。

| コマンド | 用途 |
| --- | --- |
| [`qjob submit <script>`](#ジョブの投入) | ジョブスクリプトをキューに入れます。 |
| [`qjob status [job_id]`](#ジョブの状態の表示) | 自分のジョブの一覧、または 1 つのジョブの詳細を表示します。 |
| [`qjob cancel <job_id>...`](#ジョブのキャンセル) | 待機中または実行中のジョブをキャンセルします。 |
| [`qjob log <job_id>`](#ログの閲覧) | ジョブの出力の末尾を表示します。 |
| [`qjob resources`](#資源の表示) | ノードの資源と空きを表示します。 |
| [`qjob dash`](#ダッシュボードの表示) | ダッシュボードを開きます。 |
| [`qjob completions <shell>`](#シェル補完) | シェル補完のフックを出力します。 |
| `qjob reservation ...` | 資源を特定のユーザーのために確保します。[資源の予約](reservations.ja.md)を参照してください。 |
| `qjob admin ...` | サーバーを管理します。[管理](administration.ja.md)を参照してください。 |

コマンドは、`QJOB_API_URL`(既定 `http://127.0.0.1:8000`)のデーモンと通信し、`~/.config/qjob/token` にあるトークンを送ります。すべてのコマンドは `--env-file <FILE>` を受け付けます(既定はカレントディレクトリの `.env`)。詳しくは[設定](configuration.ja.md)を参照してください。

時刻は UTC で表示します。

## ジョブの投入

```bash
qjob submit train.sh
```

CLI はスクリプトを手元で検証してから、その絶対パスと現在の作業ディレクトリをデーモンに送ります。スクリプトは、デーモンが動くサーバーからアクセスできなければなりません。デーモンは、パスの解決とディレクティブの読み取りを、投入したユーザーの権限でもう一度行います。root で動くデーモンは、そのために投入者の UID、GID、グループで補助プロセス(`qjob internal inspect`)を起動します。投入者が読めない、または入れないパスは、投入者自身に見えるとおり「見つからない」と報告されます。このため、`qjob` の実行ファイルは、すべてのユーザーが実行できるものでなければなりません。スクリプトのパス、作業ディレクトリ、ジョブ名のいずれかに制御文字を含むジョブは拒否します(422)。これらは、ほかのユーザーの端末に表示されるためです。

スクリプトか作業ディレクトリが、ログインセッションの終了時に掃除される場所(`/tmp`、`/var/tmp`、`/dev/shm`、`/run`、`$TMPDIR`、`$XDG_RUNTIME_DIR`)にあると、`qjob submit` は警告を出します。投入は拒否しません。ジョブスクリプト、ログ、作業ディレクトリは、永続的なディレクトリに置いてください。

ディレクティブは、スクリプトを編集せずにコマンドラインから上書きできます。`qjob submit` は `--name`、`--cpus`、`--gpus`、`--mem`、`--walltime`、`--priority`、`--env` を受け付け、値の書き方は `#QJOB` ディレクティブと同じです。コマンドラインで指定したオプションはスクリプトのディレクティブより優先され、上書きしなかったディレクティブはスクリプトの値のままです。

```bash
qjob submit train.sh --cpus 4 --mem 8G --priority high
```

## ジョブの状態の表示

```bash
qjob status
qjob status <job_id>
qjob status --state running
qjob status --state queued,running
qjob status --since 24h
qjob status --since 2026-05-01
qjob status --limit 50
qjob status --sort priority
qjob status --all
```

ジョブ ID を指定しなければ、`qjob status` は呼び出したユーザー自身のジョブを 1 行に 1 件ずつ一覧表示します。行の最後の列はスクリプトの絶対パスです。既定では、投入の新しいものから 20 件を、新しい順に表示します。`-n/--limit N` で表示する件数を変え(最大 1000)、`--all` で該当するジョブをすべて取得し、`--sort submitted|started|finished|priority|user` で並び順を変えます。`--since` を使うと、相対的な期間(`30m`、`24h`、`7d`)か、ISO 形式の日付または日時より後に投入されたジョブを表示します。日付と、UTC オフセットのない日時は、ローカルのタイムゾーンで解釈します(日付はその日の 0 時を表します)。`Z` や `+09:00` などのオフセットが付いたものは、そのとおりに解釈します。出力の時刻は UTC です。

`qjob status <job_id>` は、1 つのジョブを詳しく表示します。表示するのは、要求した CPU と GPU および割り当てられた ID、メモリの要求量、walltime、各時刻、終了コード、スクリプト、作業ディレクトリ、ログファイルです。失敗したジョブでは `Fail reason` も表示し、ピークが記録されたジョブでは `Peak memory` を表示します([メモリ上限](job-lifecycle.ja.md#メモリ上限)を参照)。予約のジョブでは、その予約を `Reservation` 行に表示します。順番待ち以外の理由で待っている待機中のジョブでは、その理由を `Waiting` 行に表示します([予約の中のジョブ](reservations.ja.md#予約の中のジョブ)を参照)。一覧では、予約に属するジョブが 1 つでもあれば、予約の名前を示す `RSV` 列が加わります(共有分のジョブは `—`)。

追加のフィルタ:

```bash
qjob status --user alice
qjob status --all-users
qjob status --all-users --all
```

`--all-users` は全ユーザーのジョブを、`--user USER` は特定のユーザーのジョブを表示します。どちらも、どのユーザーでも使えます。「自分のジョブ」が誰のジョブかは、デーモンがトークンから決めます。CLI は `$USER` を送りません。表示は全員に開かれていますが、ジョブのキャンセルとログの閲覧ができるのは、そのジョブの所有者と管理者だけです。CLI は、名前やパスに含まれる制御文字を `\xNN` と書いて表示します。

## ジョブのキャンセル

```bash
qjob cancel <job_id>
qjob cancel <job_id_1> <job_id_2>
qjob cancel --all
```

`qjob cancel --all` は、呼び出したユーザー自身の、待機中と実行中のジョブをキャンセルします。管理者が実行しても同じです。CLI はまず、自分が誰であるかをデーモンに問い合わせ(`GET /auth/whoami`)、そのユーザーのジョブだけをキャンセルします。この問い合わせに答えられない古いデーモンに対しては、実行を拒否します。

待機中のジョブは、そのまま `cancelled` になります。実行中のジョブは `cancelling` になり、ジョブの監視プロセスが、ジョブのプロセスグループに SIGTERM を送ります。対象は、スクリプトのメインプロセスと、それが起動したプロセスのうち、そのグループを離れていないものです。10 秒たってもメインプロセスが終了していなければ、ジョブのすべてのプロセスを `cgroup.kill` で kill します(ジョブ用 cgroup がない場合は、プロセスグループへの SIGKILL)。メインプロセスが終了したときは、それが 10 秒の間でも、ジョブがひとりでに終わったときでも、ジョブに残っているものがただちに kill されます(ジョブ用 cgroup がない場合は、プロセスグループに残っているもの)。walltime を超えたジョブも、同じように止められます。ジョブが終了したと報告されるのは、その cgroup が空になってからです。プロセスが終了できないジョブ(たとえば、ドライバの中で止まったプロセスがある場合)は、プロセスが終了するまで `running` か `cancelling` のままで、CPU と GPU を確保し続けます。

## ログの閲覧

```bash
qjob log <job_id>
qjob log <job_id> --stderr
```

API は、選んだログストリームの末尾を、大きさを制限して返します。既定の上限は 1 MiB で、サーバー側の最大は 16 MiB です。ログを取得できるのは、ジョブの所有者と管理者だけです。デーモンがログを返すのは、ログファイルの所有者がジョブのユーザーである場合だけです。ユーザーのアカウントがもう存在しないジョブには、403 を返します。ログファイルそのものもモード 0600 で作るので、ほかのユーザーはファイルシステム上でも読めません。

## 資源の表示

```bash
qjob resources
```

このコマンドは、設定した総量、現在の使用量、空いている資源、設定した GPU ID、いま空いている GPU ID、連続する空き GPU ID の最大ブロックの大きさ、メモリ上限が有効か(また実際に効いているか)、設定した walltime の上限、予約を作れる人(`Reservations` 行。`admin only` か、上限を添えた `self-service`。[予約できる人](reservations.ja.md#予約できる人)を参照)を表示します。ホストに NUMA ノードが 2 つ以上あれば、続けてノードごとの表を表示し、各ノードの CPU と GPU、そのうちいくつ空いているかを示します。

空いている ID は `Free GPU IDs` 行(空きがなければ `—`)に、最大ブロックは `GPU block` 行に表示されます。GPU を要求するジョブには、要求数以上の大きさの空きブロックが必要です。`GPU block` が要求より小さければ、`GPUs` 行に十分な空きデバイスが表示されていても、ジョブは待ちます。`GPUs` 行は数を数えたものですが、2 つの GPU 行は、実行中(および `cancelling`)のジョブに割り当てられた GPU から計算します。設定の変更で GPU ID が設定済みのリストから外されても、その ID でジョブが動き続けている間は、両者が食い違うことがあります。

予約があるときは([資源の予約](reservations.ja.md)を参照)、続けて枠ごとの表を表示します。枠とは、共有分と各予約のことです。表には、枠の GPU ID、CPU ID(範囲で表示)、メモリと、`USED` の下に実行中のジョブがそのうちどれだけを持っているかを示します。GPU と CPU は、枠の ID のうち実行中のジョブが持っているものを数え、メモリは、その枠が起動したジョブの分を数えます。最初の表は引き続きノード全体を表すので、そこで空いていると表示される GPU が、予約に入っていることもあります。予約がなければ、表示はこれまでと変わりません。

```text
$ qjob resources
RESOURCE           TOTAL      USED      FREE
--------------------------------------------
CPUs                  16         4        12
GPUs                   4         1         3
GPU IDs          0,1,2,3
Free GPU IDs       1,2,3
GPU block              3  (largest run of consecutive free GPU IDs)
Memory(MB)         65536      1024     64512
Memory limit          on
Walltime        24:00:00
Reservations  self-service (at most 2 GPUs, at most 7d)

SCOPE   GPUS  CPUS   MEM  USED
--------------------------------------------------
shared  3     12-15  16G  GPU 0/1, CPU 0/4, 1G/16G
alice   0-1   0-7    32G  GPU 1/2, CPU 4/8, 0G/32G
dave    2     8-11   16G  GPU 0/1, CPU 0/4, 0G/16G
```

この例では、alice が GPU 0 と 1 を予約する前に共有分で起動した carol のジョブが、まだ GPU 0 と CPU 0-3 で動いています。その ID は `alice` に、1 GB のメモリは `shared` に数えられています。

## ダッシュボードの表示

```bash
qjob dash
qjob dash --refresh 1.0
```

ダッシュボードは、データを REST API からだけ取得します。そのため、API トークンと `QJOB_API_URL` が必要で、データベースの URL は要りません。端末が必要で、`--refresh` は 0.1 秒以上です。`q` か Ctrl-C で終了します。

Resources 区画には `Free IDs` 行があり、いま空いている GPU ID(空きがなければ `—`)と、それに続けて `max block N` を表示します。`N` は、連続する空き ID の最大ブロックの大きさです。GPU が設定されていなければ、この行は表示されません。

予約があるときは、Reservations 区画に予約を一覧表示します。表示するのは、メンバー、状態、GPU ID、期限(`Until`)と、待機中の予約では有効になる見込みの時刻(`Ready by`。見込みがなければ `no estimate`)です。予約がなければ、この区画は表示されません。

## シェル補完

`qjob completions bash|zsh|fish` は短いフックを出力します。このフックは Tab を押すたびに `qjob` 自身に候補を問い合わせます。シェルの起動時に読み込んでください。

```bash
eval "$(qjob completions bash)"          # ~/.bashrc
eval "$(qjob completions zsh)"           # ~/.zshrc(compinit より後)
qjob completions fish | source           # ~/.config/fish/config.fish
```

コマンドとオプションのほか、`status`、`log`、`cancel` では自分のジョブの ID を補完します(`cancel` では queued と running のものだけ。zsh と fish では各ジョブの名前と状態も表示します)。`status --state` と `admin list-jobs --status` では状態を、`--sort` ではキーを補完します。ジョブ ID はデーモンから取得します。接続には `qjob status` と同じ設定を使います(行にすでに書いた `--env-file` も含みます)。2 秒以内に応答がなければ、ID は候補に出ません。フックはファイルに保存せず、起動のたびに読み込み直してください。フックと実行ファイルのバージョンが一致している必要があります。
