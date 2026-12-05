# Python 版からの移行

[ドキュメントの目次](index.ja.md) · English: [migrating-from-python.md](migrating-from-python.md)

qjob 1.x は Python で書かれていて、`release/python` ブランチに残っています。qjob 2.0 は Rust による実装です。このページでは、サーバーを Python 版から Rust 版へ移す手順と、変更点の一覧を示します。

Rust 版は、Python 版のテーブル(`public`)と並べて新しいデータベーススキーマ(`qjob`)を使い、systemd のユニットも別のものを使います。**実行中と待機中のジョブは引き継がれません**。トークンと資源設定も引き継がれません。保守時間を設けてください。

実行するユーザー: `qjob admin migrate`、`install`、`uninstall`、`up`、`down`、および他のユーザーのための `create-token` は、root(`sudo`)が実行します。データベースの URL は、root だけが読める env ファイル(`--env-file /srv/qjob/.env`)から取ります。`qjob admin list-jobs`(手順 2)と `qjob admin set-resources`(手順 5)は、管理者ユーザーが実行します。`list-jobs` は Python 版の実行ファイルと既存のトークンで、`set-resources` は Rust 版の実行ファイルと手順 5 で作成した新しいトークンで実行します。手順 1 の前に、Rust 版の `qjob` をインストールし([インストール](installation.ja.md#ビルドとインストール)を参照)、`PATH` で最初に見つかる `qjob` が新しいものであることを確かめてください。**root についても同様です**(`sudo which qjob` で確かめます。`sudo` はシェルとは違う `PATH` を使うことがあり、その場合はフルパス `/usr/local/bin/qjob` を指定してください)。Python 版の実行ファイルは通常、仮想環境の中にあり、名前も同じです。この版では `qjob --version` が `2.0.0` を表示します。`qjob admin install` は、自分を実行した実行ファイルのパスをユニットに書き込みます。

**トークンは上書きされます**。`create-token` は、対象ユーザーの `~/.config/qjob/token` を(rename によって)置き換えます。手順 5 と 6 のあと、管理者と、トークンを再発行したすべてのユーザーのトークンファイルには、Python 版のデータベースが知らないトークンが入ります。始める前に、トークンファイルをバックアップしてください(ユーザーごとに `cp -p ~/.config/qjob/token ~/.config/qjob/token.python` を実行するか、各ユーザーに実行してもらいます)。

**env ファイルは別のパーサーで読まれます**。Rust 版は `/srv/qjob/.env` を python-dotenv ではなく dotenvy で読みます([Python 版からの変更点](#python-版からの変更点)の「env ファイルの構文」の行を参照)。また、`--env-file` で指定したファイルは、全体を解析できなければなりません。手順 1 の前にファイルを確認してください。`$`、空白、バックスラッシュを含む値はシングルクォートで囲みます。各行は `NAME=value`、コメント、空行のいずれかでなければなりません。ジョブが頼りにしている変数(`CUDA_DEVICE_ORDER`、`HF_HOME`、プロキシ設定など)も確認してください。デーモンは Python 版と同じくファイルの項目をジョブに渡しますが、`DATABASE_URL` と `PG*` の接続用変数はもう渡しません。それらが必要なジョブでは、ジョブスクリプトの中で設定してください。手順 1 も同じファイルを読みます。dotenvy が異なる読み方をするデータベース URL(たとえば `$` を含むパスワード)は、手順 1 で誤った `Database:` 行として、または接続エラーや認証エラーとして現れます。

1. まず接続と権限を確認します。これは何も変更せず、Python 版の稼働中でも実行できます。

   ```bash
   qjob --env-file /srv/qjob/.env admin migrate --check
   ```

   データベースユーザーにデータベースへの `CREATE` 権限がない場合は、付与の方法が表示されます。

2. 実行中と待機中のジョブがないことを確かめてから、Python 版の 2 つのサービスを止めます。実行中と待機中のジョブは新しい版に引き継がれません。Python 版のサービスを止めると実行中のジョブは終了し、待機中のジョブは失われます。先にジョブを終わらせるか、キャンセルしてください。この時点で動いているのはまだ Python 版のサーバーで、それに確実に合うクライアントは Python 版自身のものです。そのため、2 つの `list-jobs` と、必要なら `cancel`(`/path/to/python/qjob cancel <job_id> ...`)も、Python 版の実行ファイルをフルパスで指定して実行します。

   ```bash
   /path/to/python/qjob admin list-jobs --status running
   /path/to/python/qjob admin list-jobs --status queued
   sudo systemctl stop qjob-scheduler.service qjob-server.service
   ```

3. 新しいスキーマを作成します。Python 版のテーブルはそのまま残ります。

   ```bash
   sudo qjob --env-file /srv/qjob/.env admin migrate
   ```

4. 古いユニットを削除し、新しいユニットをインストールします。

   ```bash
   sudo qjob admin uninstall
   sudo qjob admin install --env-file /srv/qjob/.env
   ```

5. デーモンを起動し、管理者トークンを作成し(新しいスキーマにはまだトークンがありません)、資源設定を入れ直します。

   ```bash
   sudo qjob admin up
   sudo qjob --env-file /srv/qjob/.env admin create-token <admin_username>
   qjob admin set-resources --cpus 32 --gpus 4 --mem 1T --max-walltime 24:00:00
   ```

6. 他のユーザーのトークンを発行し直します。

   ```bash
   sudo qjob --env-file /srv/qjob/.env admin create-token alice
   ```

7. すべて問題なく動いたら、データベースから Python 版のテーブル(`public` スキーマの `jobs`、`resources`、`api_tokens`、および存在すれば `alembic_version`)を削除します。たとえば `psql` で行います。それまでは残しておいてください。元に戻すための手段になります。

Python 版に戻すには、まず Rust 版の実行ファイルで `sudo qjob admin uninstall` を実行します(新しいユニットと logind のドロップインを削除し、ジョブを止めます)。次に、**Python 版**の実行ファイルで `sudo /path/to/python/qjob admin install --svc-env-file /absolute/path/to/.env` と `sudo /path/to/python/qjob admin up` を実行します。ユニットにそのパスが書かれるよう、実行ファイルはフルパスで指定してください。Python 版のテーブルは一度も変更されていないので、そのデータとトークンは無傷です。ただし、ディスク上のトークンファイルは Rust 版のものになっています。各ユーザーの `~/.config/qjob/token` を、バックアップから復元してください。バックアップしていないファイルがある場合、古いトークンが存在する間は、Python 版では新しいトークンを発行できません。その場合は、まず Python 版の `QJOB_DB_URL` が指すデータベースで、Python 版のテーブル `public.api_tokens` からそのユーザーの行を削除します(`psql` で `DELETE FROM public.api_tokens WHERE username = '<user>';`)。そのあと、Python 版の実行ファイルで `qjob admin create-token <user>` を実行してください。Python 版のサービスを止めた時点で実行中だったジョブは、失われています。

## Python 版からの変更点

| 項目 | Python 版 | この版 |
| --- | --- | --- |
| デーモン | `admin serve`(API)と `admin scheduler` の 2 プロセス、2 ユニット | `admin daemon` の 1 プロセス(`qjob.service`)と、ジョブ用の `qjob-jobs.service` |
| データベーススキーマ | 起動時に暗黙に作成 | `qjob admin migrate` だけが作成・更新。`qjob` スキーマに置く |
| `--workers` | uvicorn のワーカー数 | 廃止 |
| `admin install` | ユニット 2 つ。`--enable/--no-enable` | ユニット 2 つと logind のドロップイン。`--enable/--no-enable` は廃止。`--no-logind-config`、`--tls-cert`、`--tls-key` を追加 |
| `admin down` | 両方のサービスを止めます。ジョブも止まります | デーモンだけを止めます。ジョブは動き続けます。`--kill-jobs` を付けるとジョブも止めます |
| `admin daemon` | | `--job-cgroup`、`--state-dir`、`--tls-cert`、`--tls-key` |
| `admin set-resources` | | `--enforce-mem on\|off`、`--reservation-mode admin\|self`、`--reservation-max-gpus`、`--reservation-max-time` |
| 予約 | | `qjob reservation create\|list\|show\|update\|leave\|release`([資源の予約](reservations.ja.md)を参照) |
| メモリ | 要求量で数えるだけ | 既定で cgroup v2 により上限を適用。ピークメモリを記録 |
| CPU の固定 | `taskset` | `cpuset` と CPU アフィニティ |
| GPU と CPU の選び方 | 連続する GPU ID、ID の小さい CPU | NUMA を踏まえて選ぶ(上記を参照) |
| ジョブのプロセス | スケジューラの cgroup の中。再起動で止まります | `qjob-jobs.service` の中。デーモンの再起動では止まりません |
| `submit` | | 一時的な場所にあるスクリプトとディレクトリについて警告します |
| ジョブ名 | 任意のテキスト | 制御文字を含む名前は拒否(422)。制御文字を含むスクリプトのパスと作業ディレクトリも同じ |
| 投入されたスクリプトと作業ディレクトリ | サーバーが root として読み取り、解決 | 補助プロセスが、投入したユーザーとして読み取り、解決。OS アカウントのないユーザーは投入できない(403) |
| トークン | 提示した者が誰であっても受け付ける | デーモンのあるホストからの接続では、トークンの持ち主のプロセスからに限って受け付ける(`QJOB_PEER_CHECK`) |
| ジョブの一覧(`GET /jobs`) | 管理者は、`user` を指定しなければ全ユーザーのジョブを得る。ほかのユーザーの `user` は無視 | 誰でも、呼び出し側自身のジョブ。`user` は誰でも使える。CLI は `$USER` を送らない |
| `cancel --all` | `$USER` のジョブ。`$USER` のない管理者では全ユーザーのジョブ | トークンの持ち主のジョブ。持ち主は `GET /auth/whoami` が答える |
| ログファイル | モード 0644 | モード 0600 |
| 既定の `.env` | 所有者が誰であっても、カレントディレクトリから読む | ユーザー自身か root のもので、ほかの誰も書き込めない場合だけ読む |
| `status <id>` | | walltime、割り当てた CPU と GPU の ID、失敗理由、ピークメモリ、スクリプトも表示します。予約のジョブでは、その予約と待っている理由も表示します |
| `status`、`submit`、`admin list-jobs` のジョブ一覧 | | 最後の列 `SCRIPT` にスクリプトの絶対パスを表示します。予約に属するジョブがあれば `RSV` 列を加えます |
| `resources` | | メモリ上限の状態と、NUMA ノードごとの表を表示します。予約があれば、枠ごとの表も表示します |
| `dash` | 起動時にデータベースに接続します | API だけを使います。データベースの URL は不要です。予約を表示します |
| シェル補完 | typer の `--install-completion`。全ユーザーのジョブ ID | `qjob completions <shell>` が出力するフックが、Tab のたびに `qjob` に問い合わせます。ジョブ ID は現在のユーザーのものだけ |
| 出力 | メッセージは色なしで、`Error:` / `Warning:` で始まります。ヘルプは typer と rich で整形します | 端末では cargo と同じ配色で色付けします。対象は、ヘルプ、`error:` / `warning:` の接頭辞、`Submitted` などの成功メッセージの状態を表す語です。`NO_COLOR` と `CLICOLOR_FORCE` に従います |
| API のエラー | JSON `{"detail": ...}` | RFC 9457 の `application/problem+json`。`detail` の文言とステータスコードは同じです。ただし、`Authorization` ヘッダーがないか形式が誤っている場合は、`Not authenticated` ではなく `Invalid or missing token.` を返します |
| `PUT /resources` | | データベースに格納できない値(2147483647 を超えるもの)、1024 を超える GPU(`total_gpus` または `gpu_ids` の長さ)、8192 を超える `total_cpus` を拒否します(422)。walltime の上限が設定されていないときは、ジョブの walltime も同じように制限されます |
| API | | TLS、`/health`、`/openapi.json`(3.1)、`/docs`、`/auth/whoami`、`/reservations` |
| 環境変数 | | `QJOB_TLS_CERT`、`QJOB_TLS_KEY`、`QJOB_CA_CERT`、`QJOB_STATE_DIR`、`QJOB_JOB_CGROUP`、`QJOB_PEER_CHECK` を追加。`QJOB_DB_POOL_ENABLED`、`QJOB_DB_MAX_OVERFLOW` は無視。デーモンの `DATABASE_URL` と `PG*` の接続用変数は、ジョブに届かなくなりました |
| CLI の env ファイル | 環境にエクスポートします(`load_dotenv`) | 読みますが、エクスポートしません。`qjob` がそこから取るのは、自分で読む変数だけで、それも実際の環境にない場合に限ります(`QJOB_*` の設定、`HOME`、ユーザー名の変数 `LOGNAME`、`USER`、`LNAME`、`USERNAME`、`XDG_STATE_HOME`、`submit` の警告に使う `TMPDIR`/`XDG_RUNTIME_DIR`)。それ以外の項目は `qjob` プロセスに影響しないので、クライアント用のプロキシや CA の変数(`HTTPS_PROXY`、`SSL_CERT_FILE` など)は、実際の環境で設定しなければなりません。デーモンは引き続き、env ファイルの項目をジョブに渡します |
| env ファイルのエラー | 解析できない行は、警告を出して読み飛ばします | 既定の `.env` では同じです。`--env-file` で指定したファイルは、全体を解析できなければなりません(`admin daemon` では終了コード 78) |
| env ファイルの構文 | python-dotenv | dotenvy。`$NAME` は波括弧がなくても展開されます(python-dotenv が展開するのは `${NAME}` だけです)。変数名は、英字でも数字でもない最初の文字の手前で終わります(`$MY_VAR` は、`$MY` のあとに `_VAR` が続くものと読まれます)。引用符で囲まない値に、空白を含めてはいけません。シングルクォートの外では、バックスラッシュは dotenvy が知っているエスケープの始まりでなければなりません。`$`、空白、バックスラッシュを含む値は、シングルクォートで囲んでください。dotenvy はそれを文字どおりに受け取り、python-dotenv も、値に `${`、`\\`、`\'` が含まれない限り文字どおりに受け取ります。シングルクォートで囲んだ値の末尾をバックスラッシュにしてはいけません(`'abc\'`)。dotenvy はそのあとの行まで項目に読み込んで、それらの行ごと拒否します。python-dotenv もこれを読めません |
| バージョン | 1.4.0 | 2.0.0 |
