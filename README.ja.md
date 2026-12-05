# qjob

English: [README.md](README.md)

qjob は、研究室規模の単一ノード GPU サーバーのための、軽量なジョブスケジューラです。利用者は、`#QJOB` ディレクティブを書き込んだ普通のシェルスクリプトを投入します。qjob は CPU コア、GPU デバイス、メモリ、walltime、ジョブの所有ユーザー、ジョブの優先度を考慮して、投入されたジョブを実行に回します。

対象は、研究室で共有する小〜中規模の GPU サーバーです。本格的な HPC スケジューラまでは要らないものの、管理せずに実行させると資源の取り合いが起きやすい、という環境を想定しています。

qjob 2.0 は Rust による実装です。実行ファイルは `qjob` 1 つで、これがコマンドラインクライアント、デーモン(REST API とスケジューラ)、ジョブごとの監視プロセスを兼ねます。以前の Python 版を運用している場合は、[Python 版からの移行](#python-版からの移行)と [Python 版からの変更点](#python-版からの変更点)を読んでください。

## 主な機能

- シェルスクリプトによる投入。指定は先頭の `#QJOB` コメントに書きます。
- ジョブごとに CPU コア数、GPU 数、メモリ、walltime、優先度を要求できます。
- 優先度 aging と EASY 方式のバックフィル。
- ジョブと資源の状態を PostgreSQL に永続化します。スキーマのマイグレーションは明示的に行います(`qjob admin migrate`)。
- REST API。Bearer トークン認証、RFC 9457 のエラー文書、OpenAPI 3.1 の仕様を備え、TLS 1.3 も使えます(任意)。
- systemd で動かすデーモン 1 つ(`qjob.service`)と、ジョブを収める 2 つ目のユニット(`qjob-jobs.service`)。デーモンを停止、再起動、更新しても、ジョブは動き続けます。
- ジョブは投入した OS ユーザーとして、ジョブ専用の cgroup v2 のグループで動きます。CPU は `cpuset` で固定し、メモリには上限を設け(既定で有効)、ジョブの終了時にはそのプロセスを片付けます。
- NUMA を踏まえた配置。できる限り、割り当てた GPU と同じ NUMA ノードから CPU を取ります。
- `CUDA_VISIBLE_DEVICES` による GPU の割り当て。複数 GPU のジョブは、連続する GPU ID のブロックに配置します。
- 失敗理由(`walltime`、`oom`、`spawn`、`terminated`、`lost`)とピークメモリ使用量を、ジョブごとに記録します。
- REST API だけを使う端末ダッシュボード(`qjob dash`)。

## 必要なもの

- cgroup v2(unified 階層)と systemd を備えた Linux 5.14 以降(監視プロセスが `cgroup.kill` でジョブの cgroup を終了させるため)。
- PostgreSQL。
- qjob をビルドするための Rust ツールチェーン(`rust-toolchain.toml` を参照)。実行時に Python、`taskset`、`uv` は要りません。
- ジョブを投入した OS ユーザーとして実行する場合は、デーモンの root 権限。root なしで起動したデーモンは、すべてのジョブを自分と同じユーザーで実行します。

## インストール

```bash
git clone <repository-url>
cd qjob
cargo install --path crates/qjob-cli
```

`cargo install` は実行ファイルを `~/.cargo/bin` に置きます。`qjob admin install` は、自分を実行した実行ファイルの絶対パスを systemd ユニットに書き込みます。そのため、先に実行ファイルを `/usr/local/bin` など root が実行できる場所へコピーしてください。

```bash
sudo install -m 0755 ~/.cargo/bin/qjob /usr/local/bin/qjob
```

### シェル補完

`qjob completions bash|zsh|fish` は短いフックを出力します。このフックは Tab を押すたびに `qjob` 自身に候補を問い合わせます。シェルの起動時に読み込んでください。

```bash
eval "$(qjob completions bash)"          # ~/.bashrc
eval "$(qjob completions zsh)"           # ~/.zshrc(compinit より後)
qjob completions fish | source           # ~/.config/fish/config.fish
```

コマンドとオプションのほか、`status`、`log`、`cancel` では自分のジョブの ID を補完します(`cancel` では queued と running のものだけ。zsh と fish では各ジョブの名前と状態も表示します)。`status --state` と `admin list-jobs --status` では状態を、`--sort` ではキーを補完します。ジョブ ID はデーモンから取得します。接続には `qjob status` と同じ設定を使います(行にすでに書いた `--env-file` も含みます)。2 秒以内に応答がなければ、ID は候補に出ません。フックはファイルに保存せず、起動のたびに読み込み直してください。フックと実行ファイルのバージョンが一致している必要があります。

### 実行ファイルの更新

実行中の実行ファイルは、`cp` でその場に上書きできません("Text file busy")。インストール済みのファイルは coreutils の `install` コマンドで置き換え、デーモンを再起動してください。`install` は新しいファイルを書いてから、古いファイルの上に rename します。

```bash
sudo install -m 0755 target/release/qjob /usr/local/bin/qjob
sudo systemctl restart qjob
```

`qjob.service` を再起動しても、実行中のジョブには影響しません([デーモンとジョブと再起動](#デーモンとジョブと再起動)を参照)。それより前に起動した監視プロセスは、担当するジョブが終わるまで古い実行ファイルのまま動き続けます。実行ファイルのパスが変わった場合は、ユニットに新しいパスが書かれるよう、`qjob admin install` をもう一度実行してください。

## PostgreSQL の準備

qjob 用の PostgreSQL のデータベースとユーザーを作成します。

```bash
sudo apt update
sudo apt install -y postgresql postgresql-contrib
sudo systemctl enable --now postgresql
sudo -u postgres psql
```

`psql` の中で次を実行します。

```sql
CREATE USER qjob WITH PASSWORD 'your_password';
CREATE DATABASE qjob OWNER qjob;
\q
```

データベースのエンコーディングは `UTF8` でなければなりません。UTF-8 のロケールのシステムでは、これが PostgreSQL の既定です。既存のデータベースは `SHOW server_encoding;` で確認できます。

データベースの URL は、データベースに触れるすべての qjob コマンドが見つけられる場所に置きます。たとえば、root だけが読める env ファイルに書きます。

```bash
sudo mkdir -p /srv/qjob
if sudo test -e /srv/qjob/.env; then
  echo "STOP: /srv/qjob/.env exists; edit it instead of replacing it" >&2
else
  sudo install -m 0600 /dev/null /srv/qjob/.env
  echo 'QJOB_DB_URL=postgresql://qjob:your_password@localhost:5432/qjob' | sudo tee /srv/qjob/.env >/dev/null
fi
```

上のコマンドは、既存の `/srv/qjob` のパーミッションを変えず、既存の `/srv/qjob/.env`(たとえば Python 版のもの)にも手を付けません。既存のファイルについては、読めるのが root だけであることと、`QJOB_DB_URL` が書かれていることを確認してください。

URL は、Python 版で使っていた `postgresql+psycopg://...` の形式でも書けます。`+psycopg` は無視されます。

qjob はテーブルを専用のスキーマ `qjob` に置き、暗黙には何も作りません。スキーマの作成と更新は `qjob admin migrate` だけが行います。

```bash
qjob admin migrate --check    # 何も変更しない。接続、CREATE 権限、未適用のマイグレーションを報告する
qjob admin migrate            # 適用する内容を表示し、確認を求める(--yes で省略)
```

`migrate` は、何かを適用する前にスケジューラのロックを取ります。そのため、デーモン(または Python 版のスケジューラ)がデータベースを使っている間は実行を拒否します。データベースのパスワードを表示することはなく、Python 版のテーブルにも触れません。デーモンと `admin create-token` はマイグレーションを行いません。スキーマが古いか未知の場合は、`qjob admin migrate` を案内するメッセージを出して停止します。

## 管理者による初期設定

デーモンは、通常は root で実行してください。root で動かすと、qjob は各ジョブを、投入した OS ユーザーの UID と GID で起動できます。

新規インストールでは、`migrate`、`install`、`up`、`create-token`、`set-resources` の順にコマンドを実行します。

### 1. スキーマの作成

```bash
sudo qjob --env-file /srv/qjob/.env admin migrate
```

### 2. systemd ユニットのインストール

```bash
sudo qjob admin install --env-file /srv/qjob/.env
```

このコマンドは次の 2 つのユニットを書き込みます。

- `qjob.service`: デーモンです。`qjob admin daemon --job-cgroup /sys/fs/cgroup/system.slice/qjob-jobs.service ...` を実行し、失敗したら再起動し、2 つ目のユニットを必要とします。
- `qjob-jobs.service`: ジョブの入れ物です。`qjob internal hold` を実行します。これは、ユニットとその委譲された cgroup を保つだけのプロセスです。すべてのジョブは、このユニットの下の cgroup で動きます。

あわせて、systemd-logind 用に `RemoveIPC=no` を設定するドロップインを書き([ログアウトと一時ファイル](#ログアウトと一時ファイル)を参照)、systemd を再読み込みし、ホストの起動時に `qjob.service` が起動するよう有効にします。`--no-logind-config` を付けると logind の部分を省きます。`--env-file` のパスは絶対パスに直してユニットに書き込まれるので、`QJOB_DB_URL` などの変数がデーモンに読み込まれます。デーモンのオプションもユニットに固定できます。

```bash
sudo qjob admin install --env-file /srv/qjob/.env \
  --host 127.0.0.1 --port 8000 --log-level info \
  --poll-interval 30 --max-workers 64 \
  --tls-cert /srv/qjob/tls/cert.pem --tls-key /srv/qjob/tls/key.pem
```

Python 版のユニット(`qjob-server.service`、`qjob-scheduler.service`)が存在する間は、`qjob admin install` は実行を拒否します。[Python 版からの移行](#python-版からの移行)を参照してください。結果は `systemctl cat qjob.service qjob-jobs.service` で確認できます。

**待ち受けアドレスについての注意:** デーモンは既定で `127.0.0.1:8000` で待ち受けます。利用者が同じホストで qjob を使う単一ノードの構成では、これが適切です。ローカル以外のインターフェースで待ち受ける場合は、サービスを適切なネットワークのセキュリティ境界の内側に置き、TLS を使ってください([TLS](#tls) を参照)。

### 3. デーモンの起動

```bash
sudo qjob admin up
```

これで `qjob.service` が起動し、それとともに `qjob-jobs.service` も起動します。デーモンの停止については、[デーモンとジョブと再起動](#デーモンとジョブと再起動)を参照してください。ユニット(新旧とも)と logind のドロップインを削除するには、次を実行します。

```bash
sudo qjob admin uninstall
```

`qjob-jobs.service` または Python 版の `qjob-scheduler.service` が動いている場合、`uninstall` は確認を求めます。どちらを止めても実行中のジョブが終了するためです(`--yes` で確認を省きます)。

### 4. 管理者トークンの作成

最初のトークンは、利用者が API を使い始める前に、データベースに直接作成します。

```bash
sudo qjob --env-file /srv/qjob/.env admin create-token <admin_username>
```

このコマンドは、既存の OS ユーザーのトークンを作成します。データベースにはトークンの SHA-256 ハッシュだけを保存します。トークンの生の値は、対象ユーザーのホームディレクトリにある `~/.config/qjob/token` に(対象ユーザーの権限で)書き込み、一度だけ表示します。root が必要なのは、他のユーザーのトークンを作成するときだけです。`QJOB_TOKEN_PATH` は、コマンドを実行したユーザー自身のトークンにだけ適用されます。

管理者ユーザーは、次のいずれかで決まります。

- 環境変数 `QJOB_ADMIN_USERS`。ユーザー名をカンマで区切ったリストです(デーモンが読む env ファイルに設定します)。
- OS グループ `qjob_admin` への所属。

`QJOB_ADMIN_USERS` が設定されていなければ、`root` が既定の管理者ユーザーとして扱われます。

### 5. ノードの資源の設定

管理者ユーザーとして、qjob が管理する資源の総量を設定します。

```bash
qjob admin set-resources --cpus 32 --gpus 4 --mem 1T
```

`--mem` には `64G` や `512M` などを指定できます。`qjob submit --mem` と違い、`set-resources --mem` に単位のない数値を与えると、バイトではなくメガバイトと解釈されます。

`--gpus` を指定すると、GPU ID `0..N-1` を管理します。連続しない ID や、明示したデバイスの集合を管理するには、`--gpu-ids` を使います。

```bash
qjob admin set-resources --gpu-ids 0,2,5
```

複数 GPU のジョブは、連続する GPU ID にだけ配置されます([GPU の配置](#gpu-の配置)を参照)。そのため、設定した ID に欠番があると、複数 GPU のジョブが要求できる GPU の数は、連続する ID の最長区間の長さまでに限られます。それより多くの GPU を要求したジョブは、投入時に拒否されます。たとえば `0,2,5` では連続する ID の組が 1 つもないので、ジョブは GPU を 2 枚以上要求できません。`0,1,2,5` なら 3 枚まで要求できます。

GPU ID は、列挙した順ではなく昇順で扱われます。`CUDA_VISIBLE_DEVICES` も、qjob が報告する空き GPU ID も、常に昇順です。管理者が入力した順のまま表示されるのは、`qjob resources` の `GPU IDs` 行、`qjob admin set-resources` の出力(同じ表を表示します)、API の `gpu_ids` フィールドの 3 か所です。

ジョブ 1 件あたりの walltime の上限も設定できます。

```bash
qjob admin set-resources --max-walltime 24:00:00
```

walltime の上限を設定すると、walltime を明示せずに投入されたジョブはその上限を引き継ぎます。上限より長い walltime を要求したジョブは拒否されます。

ジョブのメモリ上限は、`--enforce-mem on|off` で切り替えられます([メモリ上限](#メモリ上限)を参照)。変更は、それ以降に起動するジョブに効きます。

### デーモンの手動起動(開発用・単発の利用)

開発やデバッグでは、systemd を使わずにデーモンを直接起動できます。

```bash
sudo qjob --env-file /srv/qjob/.env admin daemon --host 127.0.0.1 --port 8000 \
  --state-dir /var/lib/qjob
```

`--job-cgroup` には、ジョブ用ユニット(`qjob-jobs.service`)の cgroup を指定しなければなりません。この cgroup では、保持プロセス(`qjob internal hold`)が `holder/` の中で動いています。それ以外の cgroup を指定すると、デーモンは最初にジョブを起動しようとした時点で終了します。`--job-cgroup` を指定しなければ、ジョブ用 cgroup はありません。この場合、ジョブには CPU アフィニティだけが設定され、メモリ上限はなく、ジョブが `setsid` を呼んで残したプロセスはジョブの終了時に見つけられません。手で起動したデーモンでも、デーモン自身が停止したあとまでジョブは生き残ります。データベース 1 つにつき、動かせるデーモンは 1 つだけです。デーモンは PostgreSQL のアドバイザリロックを保持しており、2 つ目のデーモン(または Python 版のスケジューラ)は、ジョブを並行して起動する代わりに終了します。

`--state-dir`(`QJOB_STATE_DIR`)は、デーモンが実行中のジョブの起動指示と結果を置く場所です。既定は、root なら `/var/lib/qjob`、それ以外なら `$XDG_STATE_HOME/qjob` です。systemd のユニットでは、専用の `StateDirectory` が割り当てられます。

ジョブ用 cgroup に `cpuset` コントローラがない場合、デーモンは警告を出して起動し、ジョブを CPU アフィニティだけで固定します。`memory` がない場合は、メモリ上限を適用できません。このとき `GET /resources` は `mem_enforced: false` を返し、`qjob resources` もその旨を表示し、`--enforce-mem on` は拒否されます。コントローラを有効にする際にそれ以外のエラーが起きると、デーモンは終了コード 78 で停止します。これは設定の誤りを表すコードで、ユニットはこのコードでは再起動しません(`RestartPreventExitStatus=78`)。データベースのスキーマが古い場合も、同じコードを使います。

### TLS

`--tls-cert` と `--tls-key`(または `QJOB_TLS_CERT` と `QJOB_TLS_KEY`)を指定すると、デーモンは HTTPS で待ち受けます。TLS は 1.3 のみで、HTTP/2 か HTTP/1.1 を ALPN で選びます。指定しなければ、平文の HTTP で待ち受けます。クライアントは、`QJOB_API_URL` が `https://` で始まるときに TLS を使います。私設の認証局は `QJOB_CA_CERT` で指定し、システムのルート証明書に加えて信頼されます。`QJOB_API_URL` にユーザー名やパスワードを含めてはいけません。

## Python 版からの移行

Rust 版は、Python 版のテーブル(`public`)と並べて新しいデータベーススキーマ(`qjob`)を使い、systemd のユニットも別のものを使います。**実行中と待機中のジョブは引き継がれません**。トークンと資源設定も引き継がれません。保守時間を設けてください。

実行するユーザー: `qjob admin migrate`、`install`、`uninstall`、`up`、`down`、および他のユーザーのための `create-token` は、root(`sudo`)が実行します。データベースの URL は、root だけが読める env ファイル(`--env-file /srv/qjob/.env`)から取ります。`qjob admin list-jobs`(手順 2)と `qjob admin set-resources`(手順 5)は、管理者ユーザーが実行します。`list-jobs` は Python 版の実行ファイルと既存のトークンで、`set-resources` は Rust 版の実行ファイルと手順 5 で作成した新しいトークンで実行します。手順 1 の前に、Rust 版の `qjob` をインストールし([インストール](#インストール)を参照)、`PATH` で最初に見つかる `qjob` が新しいものであることを確かめてください。**root についても同様です**(`sudo which qjob` で確かめます。`sudo` はシェルとは違う `PATH` を使うことがあり、その場合はフルパス `/usr/local/bin/qjob` を指定してください)。Python 版の実行ファイルは通常、仮想環境の中にあり、名前も同じです。この版では `qjob --version` が `2.0.0` を表示します。`qjob admin install` は、自分を実行した実行ファイルのパスをユニットに書き込みます。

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

## ユーザー管理

`/health`、`/docs`、`/openapi.json` を除くすべての API 操作には、Bearer トークンが必要です。利用者は通常、トークンを次の場所に保存します。

```text
~/.config/qjob/token
```

トークンファイルは、本人だけが読めるようにしてください。

```bash
chmod 600 ~/.config/qjob/token
```

`QJOB_TOKEN_PATH` で別のパスを指定できます。

### トークンと接続元のユーザー

トークンが示すのは、呼び出し側がそのトークンを知っているということだけです。デーモンのあるホストから始まった接続については、デーモンはさらに、クライアント側のソケットを所有するユーザーをカーネルに問い合わせます(`ss` と同じ `NETLINK_SOCK_DIAG` を使います)。そして、トークンの持ち主であるユーザーのプロセスからの要求だけを受け付けます。ほかのローカルユーザーが手に入れたトークンは 403 で拒否し、トークンのユーザーとプロセスの uid をログに残します。root も例外ではなく、root のプロセスが使えるのは root のトークンだけです。別のホストのクライアントはこの方法では特定できないので、トークンだけで受け付けます。その場合は TLS を使ってください。

この検査は既定で有効です。無効にする必要があるのは次の 2 つの構成で、デーモンの env ファイルに `QJOB_PEER_CHECK=off` を書きます。1 つは同じホストにリバースプロキシを置く構成で、すべての要求がプロキシのユーザーから届きます。もう 1 つは、トークンのユーザーとは別の uid でクライアントを動かす構成で、ホストのネットワークを共有するコンテナの中の root などが当たります。検査を無効にしたデーモンは、起動時に警告をログに出します。

### API によるトークンの発行

デーモンが動いていれば、管理者はユーザーのトークンを作成できます。

```bash
qjob admin init-token --username alice
```

`--username` を省くと、現在の OS ユーザーのトークンが作成され、自動的に `~/.config/qjob/token` に保存されます。別のユーザー名を指定した場合は、トークンの生の値が一度だけ表示されます。これを安全な方法で本人に渡してください。

対象のユーザー名は、OS ユーザーとして存在しなければなりません。1 人のユーザーが持てる有効なトークンは 1 つだけです。新しいトークンを発行するには、その前に既存のトークンをデータベースで手作業で失効させる必要があります。

## ジョブスクリプトの書き方

ジョブスクリプトは普通のシェルスクリプトです。qjob は `#QJOB` ディレクティブを、先頭に連続するコメントブロック(shebang があればその後)からだけ読みます。最初の空行か、コメントでない行で解析を止めます。デーモンがディレクティブを探すのはスクリプトの先頭 1 MiB だけです。また、スクリプトは通常ファイルでなければなりません。

例:

```bash
#!/usr/bin/env bash
#QJOB --name train-vit
#QJOB --cpus 8 --gpus 1
#QJOB --mem 32G --walltime 08:00:00 --priority high

set -euo pipefail
python train.py
```

### ディレクティブ一覧

| ディレクティブ | 意味 | 既定値 |
| --- | --- | --- |
| `--name <NAME>` | 人が読むためのジョブ名。省くと、読みやすい名前がランダムに生成されます。制御文字(端末のエスケープシーケンスなど)を含む名前は拒否されます。 | 自動生成 |
| `--cpus <N>` | 要求する CPU コア数。0 より大きくなければなりません。 | `1` |
| `--gpus <N>` | 要求する GPU デバイス数。0 以上でなければなりません。GPU を 2 枚以上要求すると、連続する GPU ID に配置されます([GPU の配置](#gpu-の配置)を参照)。 | `0` |
| `--mem <SIZE>` | メモリの要求量。これがそのままジョブのメモリ上限になります([メモリ上限](#メモリ上限)を参照)。`512M`、`8G`、`1T` などの値を指定できます。単位のない値はバイトと解釈されます。 | `1G` |
| `--walltime <HH:MM:SS>` | 実時間で測った実行時間の上限。`MM:SS` も指定できます。 | 無制限。管理者が上限を設定していればその値 |
| `--priority <LEVEL\|N>` | スケジューリングの優先度。`low`、`normal`、`high`、または `0` から `100` までの整数。 | `normal`(`50`) |
| `--env <KEY[,KEY...]>` | 環境変数名のリストとして解析されます。ジョブの環境を制限するものではなく、互換性のために受け付けています。 | なし |

`qjob submit` に指定したオプション(後述)は、スクリプト内の同じディレクティブより優先されます。

優先度のラベルは、次の値に対応します。

| ラベル | 値 |
| --- | ---: |
| `low` | 20 |
| `normal` | 50 |
| `high` | 80 |

## 実行環境

qjob は各ジョブを `bash <script_path>` として起動します。ジョブは投入したユーザー(UID、GID、補助グループ)として、独自のセッションで動きます。ジョブ用 cgroup があれば、独自の cgroup でも動きます。割り当てた CPU は、`cpuset.cpus` と CPU アフィニティの両方で適用します。

作業ディレクトリは、CLI が送った、投入時のカレントディレクトリです。API に作業ディレクトリが渡されなければ、qjob はスクリプトの親ディレクトリを使います。標準出力と標準エラーは、スクリプトと同じディレクトリの `<script>.<job_id>.stdout.log` と `<script>.<job_id>.stderr.log` に書き込まれます。ファイルはモード 0600 で作られます。

スクリプトは `bash <script_path>` として実行され、これはログインシェルでも対話シェルでもありません。そのため、ジョブ自身は `/etc/profile`、`~/.profile`、`~/.bashrc` のいずれも読みません。したがって、qjob が組み立てた環境が、スクリプトから見える環境のすべてです。

ジョブの環境には、次の変数が設定されます。

| 変数 | 値 |
| --- | --- |
| `QJOB_JOB_ID` | 12 文字の小文字の 16 進数によるジョブ ID。 |
| `QJOB_JOB_NAME` | ジョブ名。 |
| `QJOB_USER` | 投入したユーザーの名前。 |
| `CUDA_VISIBLE_DEVICES` | 割り当てた GPU デバイス ID のカンマ区切り。CPU だけのジョブでは空文字列。 |
| `CUDA_DEVICE_ORDER` | `PCI_BUS_ID`。ただし、デーモンの環境かデーモンの env ファイルで設定されている場合は、その値を保ちます。`PCI_BUS_ID` では、`CUDA_VISIBLE_DEVICES` のデバイス番号が `nvidia-smi` の表示する番号と一致します。 |
| `HOME` | 投入したユーザーのホームディレクトリ(パスワードデータベースから取得)。 |
| `USER`、`LOGNAME` | 投入したユーザーの名前。 |
| `SHELL` | 投入したユーザーのログインシェル。 |
| `PATH` | 投入したユーザーのログイン時の PATH(下記を参照)。systemd がデーモンに与える最小限の PATH ではありません。 |

`PATH` は、ユーザーごとに次の順で決まり、デーモンが動いている間キャッシュされます。

1. デーモンの環境の `QJOB_JOB_PATH`(設定されている場合)。すべてのジョブで 1 つの PATH に固定したいときに使います。
2. ユーザー自身のログインシェル。そのユーザーの最初のジョブが起動するときに一度だけ、そのユーザーとしてシェルを直接実行して問い合わせます(PAM を通さないので、logind のセッションは開きません)。これで `/etc/profile` と `~/.profile` が適用されるため、conda、pyenv、`~/.local/bin` の設定が反映されます。問い合わせに失敗すると、その後 1 分間は以降の候補を使い、そのあと再び問い合わせます。シェルが終了すると、問い合わせのプロセスグループの中でプロファイルが起動したものはすべて kill されます。そのため、シェルのプロファイルから起動したバックグラウンドのデーモンは、問い合わせのあとまで残りません。
3. `/etc/login.defs` の `ENV_PATH`(root の場合は `ENV_SUPATH`)。
4. 組み込みの既定値 `/usr/local/bin:/usr/bin:/bin:/usr/local/sbin:/usr/sbin:/sbin`。

`~/.local/bin` と `~/bin` が存在し、まだ含まれていなければ、候補 2 から 4 で決まった PATH の先頭に追加されます。`QJOB_JOB_PATH` で固定した PATH は、そのまま使います。

それ以外の点では、ジョブの環境は、デーモンの環境にデーモンの env ファイル(`--env-file`)の項目を加えたものから始まります(実際の環境にある変数がファイルより優先されます)。そのため、Python 版と同じく、ユニットファイルや env ファイルで設定した変数はジョブに届きます。ただし、デーモン自身、デーモンを起動したセッション、デーモンのデータベース接続を表す変数は除かれます。

- systemd のサービスの状態: `INVOCATION_ID`、`JOURNAL_STREAM`、`NOTIFY_SOCKET`、`LISTEN_*`、`WATCHDOG_*`、`*_DIRECTORY`。
- デーモンを起動した人のセッション: すべての `XDG_*` と `SSH_*` の変数、`DBUS_SESSION_BUS_ADDRESS`、`SUDO_*`、`MAIL`、`PWD`、`OLDPWD`、`DISPLAY`、`WAYLAND_DISPLAY`、`XAUTHORITY`、`TMUX`、`TMUX_PANE`、`STY`、`KRB5CCNAME`、および一時ディレクトリの変数 `TMPDIR`、`TMP`、`TEMP`、`TEMPDIR`。一時ディレクトリの変数は、ログアウトで消える場所を指していることがあります。
- デーモン自身のインタープリタの設定: `VIRTUAL_ENV`、`PYTHONPATH`、`PYTHONHOME`、`CONDA_*`、`LD_PRELOAD`。これらを残すと、すべてのジョブの中で `python` が乗っ取られます。
- デーモンのすべての `QJOB_*` 変数(データベース URL、管理者のリスト、トークンのパス、TLS の設定など)。ジョブ自身の `QJOB_JOB_ID`、`QJOB_JOB_NAME`、`QJOB_USER` は、そのあとで追加されます。
- データベース接続の既定値: `DATABASE_URL` と、libpq と sqlx が接続設定として読む `PG*` 変数(`PGHOST`、`PGPORT`、`PGUSER`、`PGPASSWORD`、`PGPASSFILE`、`PGSERVICE`、`PGSSL*` の各変数など)。`PGTZ` など、それ以外の `PG*` 変数は渡されます。

## コマンドラインの使い方

すべてのコマンドは `--env-file <FILE>` を受け付けます(既定はカレントディレクトリの `.env`)。ファイルがなければ無視します。`--env-file` で指定したファイルを読めない場合や、解析できない行がある場合はエラーになります(`qjob admin daemon` では、systemd が再起動しないよう、終了コード 78 で終了します)。既定の `.env` では警告を出し、残りの行を使います。メッセージにはファイル名と行番号を示し、行の内容は出しません。すでに環境にある変数は、ファイルより優先されます。このファイルは qjob 自身の設定です。項目は `qjob` プロセスの環境にエクスポートされないので、クライアント用の `HTTPS_PROXY` や `SSL_CERT_FILE` などの変数は、実際の環境で設定しなければなりません。項目がほかのプログラムに届くのはデーモンだけで、デーモンは env ファイルの項目をジョブに渡します([実行環境](#実行環境)を参照)。ファイルは dotenvy で読みます。その構文は、いくつかの点で python-dotenv と異なります([Python 版からの変更点](#python-版からの変更点)を参照)。

時刻は UTC で表示します。

### ジョブの投入

```bash
qjob submit train.sh
```

CLI はスクリプトを手元で検証してから、その絶対パスと現在の作業ディレクトリをデーモンに送ります。スクリプトは、デーモンが動くサーバーからアクセスできなければなりません。デーモンは、パスの解決とディレクティブの読み取りを、投入したユーザーの権限でもう一度行います。root で動くデーモンは、そのために投入者の UID、GID、グループで補助プロセス(`qjob internal inspect`)を起動します。投入者が読めない、または入れないパスは、投入者自身に見えるとおり「見つからない」と報告されます。このため、`qjob` の実行ファイルは、すべてのユーザーが実行できるものでなければなりません。スクリプトのパス、作業ディレクトリ、ジョブ名のいずれかに制御文字を含むジョブは拒否します(422)。これらは、ほかのユーザーの端末に表示されるためです。

スクリプトか作業ディレクトリが、ログインセッションの終了時に掃除される場所(`/tmp`、`/var/tmp`、`/dev/shm`、`/run`、`$TMPDIR`、`$XDG_RUNTIME_DIR`)にあると、`qjob submit` は警告を出します。投入は拒否しません。ジョブスクリプト、ログ、作業ディレクトリは、永続的なディレクトリに置いてください。

ディレクティブは、スクリプトを編集せずにコマンドラインから上書きできます。`qjob submit` は `--name`、`--cpus`、`--gpus`、`--mem`、`--walltime`、`--priority`、`--env` を受け付け、値の書き方は `#QJOB` ディレクティブと同じです。コマンドラインで指定したオプションはスクリプトのディレクティブより優先され、上書きしなかったディレクティブはスクリプトの値のままです。

```bash
qjob submit train.sh --cpus 4 --mem 8G --priority high
```

### ジョブの状態の表示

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

`qjob status <job_id>` は、1 つのジョブを詳しく表示します。表示するのは、要求した CPU と GPU および割り当てられた ID、メモリの要求量、walltime、各時刻、終了コード、スクリプト、作業ディレクトリ、ログファイルです。失敗したジョブでは `Fail reason` も表示し、ピークが記録されたジョブでは `Peak memory` を表示します([メモリ上限](#メモリ上限)を参照)。

追加のフィルタ:

```bash
qjob status --user alice
qjob status --all-users
qjob status --all-users --all
```

`--all-users` は全ユーザーのジョブを、`--user USER` は特定のユーザーのジョブを表示します。どちらも、どのユーザーでも使えます。「自分のジョブ」が誰のジョブかは、デーモンがトークンから決めます。CLI は `$USER` を送りません。表示は全員に開かれていますが、ジョブのキャンセルとログの閲覧ができるのは、そのジョブの所有者と管理者だけです。CLI は、名前やパスに含まれる制御文字を `\xNN` と書いて表示します。

### ジョブのキャンセル

```bash
qjob cancel <job_id>
qjob cancel <job_id_1> <job_id_2>
qjob cancel --all
```

`qjob cancel --all` は、呼び出したユーザー自身の、待機中と実行中のジョブをキャンセルします。管理者が実行しても同じです。CLI はまず、自分が誰であるかをデーモンに問い合わせ(`GET /auth/whoami`)、そのユーザーのジョブだけをキャンセルします。この問い合わせに答えられない古いデーモンに対しては、実行を拒否します。

待機中のジョブは、そのまま `cancelled` になります。実行中のジョブは `cancelling` になり、ジョブの監視プロセスが、ジョブのプロセスグループに SIGTERM を送ります。対象は、スクリプトのメインプロセスと、それが起動したプロセスのうち、そのグループを離れていないものです。10 秒たってもメインプロセスが終了していなければ、ジョブのすべてのプロセスを `cgroup.kill` で kill します(ジョブ用 cgroup がない場合は、プロセスグループへの SIGKILL)。メインプロセスが終了したときは、それが 10 秒の間でも、ジョブがひとりでに終わったときでも、ジョブに残っているものがただちに kill されます(ジョブ用 cgroup がない場合は、プロセスグループに残っているもの)。walltime を超えたジョブも、同じように止められます。ジョブが終了したと報告されるのは、その cgroup が空になってからです。プロセスが終了できないジョブ(たとえば、ドライバの中で止まったプロセスがある場合)は、プロセスが終了するまで `running` か `cancelling` のままで、CPU と GPU を確保し続けます。

### ログの閲覧

```bash
qjob log <job_id>
qjob log <job_id> --stderr
```

API は、選んだログストリームの末尾を、大きさを制限して返します。既定の上限は 1 MiB で、サーバー側の最大は 16 MiB です。ログを取得できるのは、ジョブの所有者と管理者だけです。デーモンがログを返すのは、ログファイルの所有者がジョブのユーザーである場合だけです。ユーザーのアカウントがもう存在しないジョブには、403 を返します。ログファイルそのものもモード 0600 で作るので、ほかのユーザーはファイルシステム上でも読めません。

### 資源の表示

```bash
qjob resources
```

このコマンドは、設定した総量、現在の使用量、空いている資源、設定した GPU ID、いま空いている GPU ID、連続する空き GPU ID の最大ブロックの大きさ、メモリ上限が有効か(また実際に効いているか)、設定した walltime の上限を表示します。ホストに NUMA ノードが 2 つ以上あれば、続けてノードごとの表を表示し、各ノードの CPU と GPU、そのうちいくつ空いているかを示します。

空いている ID は `Free GPU IDs` 行(空きがなければ `—`)に、最大ブロックは `GPU block` 行に表示されます。GPU を要求するジョブには、要求数以上の大きさの空きブロックが必要です。`GPU block` が要求より小さければ、`GPUs` 行に十分な空きデバイスが表示されていても、ジョブは待ちます。`GPUs` 行は数を数えたものですが、2 つの GPU 行は、実行中(および `cancelling`)のジョブに割り当てられた GPU から計算します。設定の変更で GPU ID が設定済みのリストから外されても、その ID でジョブが動き続けている間は、両者が食い違うことがあります。

### ダッシュボードの表示

```bash
qjob dash
qjob dash --refresh 1.0
```

ダッシュボードは、データを REST API からだけ取得します。そのため、API トークンと `QJOB_API_URL` が必要で、データベースの URL は要りません。端末が必要で、`--refresh` は 0.1 秒以上です。`q` か Ctrl-C で終了します。

Resources 区画には `Free IDs` 行があり、いま空いている GPU ID(空きがなければ `—`)と、それに続けて `max block N` を表示します。`N` は、連続する空き ID の最大ブロックの大きさです。GPU が設定されていなければ、この行は表示されません。

## 管理コマンド

| コマンド | 用途 |
| --- | --- |
| `qjob admin migrate [--check] [--yes]` | データベーススキーマを作成または更新します。データベースの URL が必要です。 |
| `qjob admin install` | systemd ユニットと logind のドロップインを書き込み、systemd を再読み込みし、`qjob.service` を有効にします。root が必要です。 |
| `qjob admin uninstall [--yes]` | ユニット(新しいものと Python 版のもの)と logind のドロップインを、停止、無効化、削除します。root が必要です。 |
| `qjob admin up` | `qjob.service` を起動します(それとともに `qjob-jobs.service` も起動します)。root が必要です。 |
| `qjob admin down [--kill-jobs]` | `qjob.service` を停止します。実行中のジョブは動き続けます。`--kill-jobs` を付けると `qjob-jobs.service` も停止し、実行中のジョブはすべて終了します。root が必要です。 |
| `qjob admin create-token <username>` | データベースに直接トークンを作成します。初期設定や復旧に使います。他のユーザーのトークンを作成するには root が必要です。 |
| `qjob admin init-token [--username USER]` | API を通じてトークンを作成します。管理者トークンが必要です。 |
| `qjob admin set-resources` | CPU の総数、GPU 数または GPU ID、メモリ、walltime の上限、メモリ上限の切り替えを更新します。管理者権限が必要です。 |
| `qjob admin list-jobs [--status STATE]` | 全ユーザーのジョブを一覧表示します。どのユーザーでも実行できます。`qjob status --all-users --all` と同じです。 |
| `qjob admin daemon` | systemd を使わずにデーモンを直接動かします。ジョブを各ユーザーとして実行するには root が必要です。 |
| `qjob completions <bash\|zsh\|fish>` | シェル補完のフックを出力します([シェル補完](#シェル補完)を参照)。 |

## ジョブのライフサイクル

qjob は、ジョブの状態として次を使います。

| 状態 | 意味 |
| --- | --- |
| `queued` | ジョブは受け付けられ、資源を待っています。 |
| `running` | デーモンが資源を割り当て、ジョブを起動しました。 |
| `cancelling` | 実行中のジョブにキャンセルが要求され、終了処理中です。 |
| `done` | ジョブのスクリプトが終了コード `0` で終了し、ほかの終了状態が優先されませんでした(下記を参照)。 |
| `failed` | ジョブが終了コード `0` で終わらなかったか、kill されたか、起動できませんでした。 |
| `cancelled` | ジョブは完了前にキャンセルされました。 |

`failed` のジョブには、失敗理由が付くことがあります(`qjob status <job_id>` では `Fail reason` として表示され、API のフィールドは `fail_reason` です)。

| 理由 | 意味 |
| --- | --- |
| `walltime` | ジョブが walltime を超えたため、kill されました。 |
| `oom` | ジョブがメモリ上限を超え、カーネルに kill されました(ジョブ全体がまとめて kill されます)。 |
| `spawn` | ジョブを起動できませんでした(たとえば、ユーザーが存在しない、スクリプトを実行できなかった、ジョブの cgroup を作成できなかった場合)。ホストがジョブの監視プロセスをまったく起動できない場合は、ジョブは `failed` にならず、キューに戻ります([デーモンとジョブと再起動](#デーモンとジョブと再起動)を参照)。 |
| `terminated` | 監視プロセスが外部から SIGTERM を受けて、ジョブが止められました(ホストの停止や `qjob admin down --kill-jobs` など)。 |
| `lost` | 監視プロセスが結果を残さずに消えました(たとえば SIGKILL で kill された場合)。ジョブのプロセスは止められます。 |

実行中のジョブが終わると、次の規則のうち最初に当てはまるものが、その状態を決めます。

1. `cancelling` だったジョブは、終了コードにかかわらず `cancelled` になります。
2. 監視プロセスが結果を残さなかったジョブは、理由 `lost` の `failed` になります。
3. 起動できなかったジョブ、walltime を超えたジョブ、外部から止められたジョブは、スクリプトが終了コード `0` で終わっていても、それぞれ理由 `spawn`、`walltime`、`terminated` の `failed` になります。
4. メモリ上限を超えたためにカーネルがプロセスを kill し、かつスクリプトが `0` 以外の終了コードで終わったジョブは、理由 `oom` の `failed` になります。
5. スクリプトが終了コード `0` で終わったジョブは、ジョブのプロセスがメモリ上限を超えて kill されていても、`done` になります。
6. それ以外のジョブは、理由のない `failed` になり、終了コードが表示されます。

## デーモンとジョブと再起動

各ジョブは、それぞれ専用の小さな監視プロセスに見守られています。監視プロセスは、`qjob-jobs.service` の cgroup の中、ジョブの cgroup の外で動きます。デーモンとジョブは別々のユニットなので、次のようになります。

- デーモンを停止・再起動しても(`systemctl restart qjob`、`qjob admin down`、実行ファイルの更新)、ジョブにシグナルが送られることはありません。ジョブは `qjob-jobs.service` の下で動き続け、制限も効いたままです。待機中のジョブは、次の起動まで待ちます。その間に終わったジョブの結果は、次の起動時に回収されます。
- `qjob admin down --kill-jobs` を実行するか、`qjob-jobs.service` を停止すると、実行中のジョブはすべて終了し、理由 `terminated` の `failed` になります。ホストの停止でも同じです。
- 監視プロセスはジョブの cgroup の外にいるので、ジョブが自分のプロセスをすべて kill しても、メモリを使い果たしても、結果の記録を妨げることはできません。
- デーモンの動作中にジョブ用ユニットが止まると(たとえば、その保持プロセスが死んだ場合)、systemd は実行中のジョブを終了させます。それらのジョブは、理由 `terminated`(監視プロセスが結果を書く前に kill された場合は `lost`)の `failed` として記録されます。記録するのは、監視プロセスの終了に気付いた場合は動作中のデーモンで、そうでなければ次の起動時のデーモンです。待機中のジョブは待機中のままです。デーモンは、スケジューリングでジョブを起動する前に、ジョブ用ユニットがそれらを受け入れられるかを確かめるからです。その後デーモンはエラーで終了し、systemd がデーモンを再起動し、`Requires=` によってジョブ用ユニットも再起動します。両方が戻ると、待機中のジョブが起動します。デーモンが黙って制限なしで動き続けることはありません。
- ホストがジョブの監視プロセスを起動できない失敗(状態ディレクトリに書き込めない、実行ファイルがない、など)も同様で、それを理由に `failed` になるジョブはありません。そのジョブと、同じスケジューリングで起動するはずだった他のジョブはキューに戻り、デーモンはただちにエラーで終了します。失敗が続くと再起動を繰り返しますが、ジョブは失われません(原因は `journalctl -u qjob` で分かります)。

起動時に、デーモンはデータベースと実際に動いているものを照合し、食い違いを正します。データベースでは実行中なのに監視プロセスがいなくなっているジョブは、理由 `lost` の `failed` にします。

### ログアウトと一時ファイル

systemd-logind は、`RemoveIPC=yes`(一部のディストリビューションでは既定)のとき、ユーザーの最後のログインセッションが終わると、そのユーザーの `/dev/shm` のファイルと System V IPC オブジェクトを削除します。ジョブはログインセッションに属さないので、共有メモリを名前で使うジョブや、`/dev/shm` にデータを置くジョブは、ユーザーがログアウトすると壊れてしまいます。そのため `qjob admin install` は、logind のドロップインで `RemoveIPC` を無効にします(`--no-logind-config` を付けた場合を除きます)。また、デーモンは起動時に実効値を調べ、まだ有効なら警告を出します。同じ理由で、ジョブは `TMPDIR` や `XDG_RUNTIME_DIR` などのセッションの変数を引き継がず、`qjob submit` は消えるおそれのあるディレクトリについて警告します。

## メモリ上限

メモリ上限は cgroup v2 で適用し、既定で有効です。

- `--mem` を付けずに投入したジョブの上限は 1 GB です。要求量がそのまま上限になります。ジョブの `memory.max` は要求したサイズになり、ジョブのスワップは無効になり、上限を超えるとカーネルがジョブ全体を kill します(`memory.oom.group`)。ジョブは理由 `oom` の `failed` で終わり、隣のジョブは影響を受けません。
- ジョブが tmpfs に書いたファイルは、そのジョブの上限に数えられます。tmpfs のメモリは回収できないためです。`/tmp` が tmpfs のホストでは、`/tmp` と `/dev/shm` に書いたファイルがジョブのメモリを使います。
- ページキャッシュもジョブのメモリに数えますが、上限に達すると回収されます。そのため、大量のファイルを読み書きすると、OOM で kill される代わりに I/O が遅くなります。
- `qjob status <job_id>` は `Peak memory` を表示します。これは、ジョブの実行中に監視プロセスが数秒おきに採取した、匿名メモリと共有メモリ(tmpfs と共有マッピング)の和の最大値です。ページキャッシュは含まないので、似たジョブに必要な `--mem` のよい目安になります。ただし、2 回の採取の間の短いスパイクは見逃すことがあります。何も採取できなかったジョブには、ピークを表示しません。
- 切り替えは `qjob admin set-resources --enforce-mem on|off` で行い、それ以降に起動するジョブに効きます。上限が実際に効いているかは、`qjob resources`(と `GET /resources` の `mem_enforced`)で分かります。ジョブ用 cgroup に `memory` コントローラがない場合や、デーモンが `--job-cgroup` なしで動いている場合は、効いていません。

## スケジューリングの方式

デーモンは、`--poll-interval` 秒ごと(既定 30)と、ジョブが投入・キャンセル・終了したときに、スケジューリングを行います。1 回のスケジューリングでは、次の処理を行います。

1. 終了したジョブを照合し、その資源を解放します。
2. 待機中のジョブを取得します。
3. 候補を、実効優先度と投入時刻で並べます。
4. 空いている CPU、GPU、メモリに収まり、連続する空き GPU ID のブロックを割り当てられるジョブを起動します([GPU の配置](#gpu-の配置)を参照)。同時に動かすジョブは、最大 `--max-workers` 件(既定 64)です。
5. 先頭のジョブが詰まっていて、walltime の分かっている実行中のジョブから安全な予約ウィンドウを見積もれる場合は、EASY 方式のバックフィルを行います。

実効優先度は次のように計算します。

```text
effective_priority = min(100, base_priority + aging_factor * waiting_hours)
```

aging 係数は、待ち時間 1 時間あたり優先度 5 ポイントです。バックフィルするジョブは、見積もった予約ウィンドウの 90 % 以内に収まらなければなりません。

使用中の資源は、カウンタではなくデータベースにある実行中のジョブから導出するので、ずれることはありません。

### GPU の配置

GPU を要求したジョブは、連続する GPU ID のブロックに配置されます。ブロックのどの ID も、設定した GPU ID のいずれかでなければなりません。たとえば、GPU 2 枚のジョブにとって GPU 2 と 3 は有効なブロックですが、GPU 1 と 3 は、両方空いていても有効なブロックではありません。候補のブロックが複数あるときは、ジョブを CPU の近くに置くもの([NUMA を踏まえた配置](#numa-を踏まえた配置)を参照)と、大きな空き区間を崩さないものを優先します。NUMA ノードが 1 つのホストでは、ブロックを次のように選びます。

- 十分な長さのある、連続する空き ID の区間のうち、最も短いものを使います(best fit)。長い区間を、大きなジョブのために残すためです。そのため、GPU 1 枚のジョブは、長い区間の中の GPU より、孤立した空き GPU を優先して使います。
- 区間の中では、中央のブロックより、区間のどちらかの端のブロックを優先します。中央を取ると、区間が 2 つに割れるためです。
- それでも同等の候補が複数あれば、開始 ID が最も小さいものを使います。

たとえば GPU 0 から 3 を設定していて GPU 2 が使用中なら、空き区間は `0,1` と `3` です。GPU 1 枚のジョブは GPU 3 に、GPU 2 枚のジョブは GPU 0 と 1 に配置されます。

ブロックが必要なので、空いている GPU の数が足りていても、ジョブが待つことがあります。GPU 0 から 3 を設定していて GPU 1 と 2 が使用中なら、GPU 0 と 3 は空いていますが連続していないので、GPU 2 枚のジョブは待ちます。このようなジョブは、ほかの詰まった先頭ジョブと同じく、後ろのジョブをせき止めます。後ろのジョブを起動できるのは EASY 方式のバックフィルだけで、バックフィルするジョブにも、自分用の連続する空き GPU ID のブロックが必要です。

バックフィルは、詰まったジョブがいつ起動できるかの見積もりに依存し、その見積もりは実行中のジョブの walltime から求めます。見積もれない場合(たとえば、実行中のジョブに walltime がない場合)は、詰まったジョブより後ろのジョブは何も起動されず、キュー全体が待ちます。そのため、`qjob admin set-resources --max-walltime` で walltime の上限を設定することをお勧めします。そうすれば、walltime なしで投入されたジョブはその上限を引き継ぎます。

現在の設定では決して満たせない待機中のジョブは、キューをせき止めずに飛ばされます。これは、ジョブの投入後に管理者がノードの資源を変更した場合に起こり得ます。たとえば、`--cpus` や `--mem` を小さくした場合や、連続する ID の区間が短くなる `--gpu-ids` のリストを設定した場合です。投入時に拒否されるのは、その時点の設定で満たせない要求だけだからです。飛ばされたジョブは `queued` のままで、設定が許すようになれば起動します。デーモンは飛ばしたジョブについて、`Skipping job <job_id>` で始まるメッセージで警告をログに出します。systemd の場合は、次のようにして確認できます。

```bash
journalctl -u qjob | grep "Skipping job"
```

### NUMA を踏まえた配置

起動時に、デーモンは sysfs から NUMA トポロジを読みます。読むのは、ノードとその CPU、ノード間の距離、各物理コアのハイパースレッド、各 NVIDIA GPU が接続されたノードです(GPU には PCI バスの順に番号を付けます。これは `CUDA_DEVICE_ORDER=PCI_BUS_ID` と同じ番号です)。メモリだけのノード(CPU のないノード)は、CPU のないノードとして保持します。それらはノードごとの表に載り、ホストのノードが 1 つか複数かの判定にも数えられます。この判定は、所属ノードが分からない GPU の扱いに影響します(下の最後の項目を参照)。検出結果は、`qjob resources` と `GET /resources` で確認できます。配置が決めるのは、ジョブに*どの* ID を割り当てるかだけです。ジョブを起動できるかどうかは、上で説明したとおりに決まります。

- **GPU ジョブ**: 候補のブロックのうち、またがる NUMA ノードが最も少ないものを優先します。次に、自分のノードで不足する CPU が最も少ないもの、次に best fit、次に区間の端にあるブロック、最後に最も小さい ID の順で比べます。CPU は、割り当てた GPU のノードから取り(ブロックが複数のノードにまたがるときは、各ノードの GPU の数に比例して配分します)、足りなければ最も近いほかのノードから取ります。局所性は優先されるだけで、必須の条件ではありません。ローカルのノードに空き CPU がなければ、ジョブは待たずに、別のノードの CPU で起動します。
- **CPU だけのジョブ**: 空いている GPU のそばの CPU は、できるだけ GPU ジョブのために残します。空き GPU のために取っておく CPU を使い切らずにジョブを収められるノードを、優先して選びます。
- **ノード内**: 物理コア単位で、ID の昇順に使います。全スレッドが空いているコアを先に使い、1 つのコアのスレッドは同じジョブに割り当てます。コアを別のジョブと共有するのは、ほかに空きがないときだけです。
- **メモリ**: ノードに拘束しません(`cpuset.mems` は書きません)。CPU を固定していれば、カーネルは既定でローカルノードからメモリを確保します。
- GPU の所属ノードが分からないとき、その GPU は、ノードが 1 つのホストではその唯一のノードに属するものとし、ノードが複数のホストでは「ノード不問」として扱います。

例として、48 コアのソケットが 2 つと GPU 8 枚を備え、ノード 0 に CPU 0-47 と GPU 0-3、ノード 1 に CPU 48-95 と GPU 4-7 があるホストを考えます。

| 状況 | 要求 | 割り当て |
| --- | --- | --- |
| 空の状態 | GPU 2 枚、CPU 24 個 | GPU 0-1、CPU 0-23 |
| GPU 0-3 が使用中 | GPU 2 枚、CPU 24 個 | GPU 4-5、CPU 48-71 |
| 空き GPU が 2-7 | GPU 4 枚、CPU 48 個 | GPU 4-7、CPU 48-95(ブロック 2-5 は 2 つのノードにまたがるため選ばれない) |

## REST API の概要

CLI は内部で REST API を使います。最後の 3 つを除くすべてのエンドポイントで、Bearer トークンが必要です。

| メソッド | パス | 用途 |
| --- | --- | --- |
| `POST` | `/auth/token` | OS ユーザーのトークンを作成します。管理者のみ。 |
| `GET` | `/auth/whoami` | 呼び出し側のトークンの持ち主であるユーザーと、そのユーザーが管理者かどうかを返します。 |
| `POST` | `/jobs` | ジョブを投入します。 |
| `GET` | `/jobs` | ジョブを一覧表示します。フィルタを指定できます。対象は、呼び出し側自身のジョブ、`user` で指定したユーザーのジョブ、`all_users=true` を付けたときの全員のジョブのいずれかです。 |
| `GET` | `/jobs/{job_id}` | ジョブの記録を取得します。 |
| `DELETE` | `/jobs/{job_id}` | ジョブをキャンセルします。 |
| `GET` | `/jobs/{job_id}/log` | stdout または stderr のログの末尾を読みます。 |
| `GET` | `/resources` | 設定された資源と使用中の資源、空いている GPU ID、連続する空き GPU ID の最大ブロック、メモリ上限の設定(`enforce_mem`、`mem_enforced`)、NUMA ノードを読みます。 |
| `PUT` | `/resources` | 資源の上限を更新します。管理者のみ。 |
| `GET` | `/health` | 生存確認。トークン不要。 |
| `GET` | `/openapi.json` | OpenAPI 3.1 の仕様。トークン不要。 |
| `GET` | `/docs` | 対話的な文書(Scalar UI)。トークン不要。このページは CDN からスクリプトを読み込みます。 |

ジョブの記録には、Python 版のフィールドに加えて、`walltime_sec`、`assigned_cpus`、`assigned_gpus`、`fail_reason`、`peak_mem_mb`(何も採取できなかったときは null)、`script_path`(シンボリックリンクを解決したスクリプトの絶対パス)が含まれます。

エラーは RFC 9457 の Problem Details 文書(`application/problem+json`)で、メッセージは `detail` に入ります。`Authorization` ヘッダーがないか形式が誤っている場合は 401 で、`Invalid or missing token.` を返します。真偽値のクエリパラメータは `true` と `false` だけを受け付けます(`all_users=1` は 422)。リクエストボディが大きすぎる場合は 413 です。

リクエストの例:

```bash
curl -H "Authorization: Bearer $(cat ~/.config/qjob/token)" \
  http://127.0.0.1:8000/jobs
```

## 環境変数

| 変数 | 説明 | 既定値 |
| --- | --- | --- |
| `QJOB_DB_URL` | PostgreSQL の URL(`postgresql://` または `postgresql+psycopg://`)。`admin daemon`、`admin migrate`、`admin create-token` で必要です。 | なし |
| `QJOB_DB_POOL_SIZE` | デーモンのデータベース接続プールの大きさ。 | `5` |
| `QJOB_API_URL` | CLI が使うベース URL。認証情報を含めてはいけません。 | `http://127.0.0.1:8000` |
| `QJOB_TOKEN_PATH` | ローカルの API トークンファイルのパス。 | `~/.config/qjob/token` |
| `QJOB_CA_CERT` | `https://` の URL に対して、システムのルート証明書に加えて信頼する認証局の PEM ファイル。 | なし |
| `QJOB_ADMIN_USERS` | 管理者のユーザー名(カンマ区切り)。 | `root` |
| `QJOB_JOB_PATH` | すべてのジョブに与える PATH。ユーザーごとのログインシェルの問い合わせを省きます。 | なし |
| `QJOB_STATE_DIR` | デーモンの状態ディレクトリ(`--state-dir` と同じ)。 | root なら `/var/lib/qjob`、それ以外は `$XDG_STATE_HOME/qjob` |
| `QJOB_JOB_CGROUP` | ジョブを動かす、委譲された cgroup v2 のディレクトリ(`--job-cgroup` と同じ)。ジョブ用ユニットの cgroup で、その `holder/` で `qjob internal hold` が動いています。 | なし |
| `QJOB_TLS_CERT`、`QJOB_TLS_KEY` | PEM 形式の証明書チェーンと秘密鍵。両方を設定すると、デーモンは HTTPS で待ち受けます。 | なし |
| `QJOB_PEER_CHECK` | `on` または `off`。デーモンのあるホストからの接続で、トークンをその持ち主のプロセスからに限って受け付けるかどうか([トークンと接続元のユーザー](#トークンと接続元のユーザー)を参照)。 | `on` |

Python 版の `QJOB_DB_POOL_ENABLED` と `QJOB_DB_MAX_OVERFLOW` は受け付けますが、無視します。プールは常に使います。

`--env-file` オプション(既定 `.env`)は、ファイルがあればそこから変数を読み込みます。すでに環境に設定されている変数が優先されます。カレントディレクトリにある既定の `.env` を読むのは、そのファイルが実行したユーザーか root のもので、ほかの誰も書き込めない場合だけです(グループの書き込み権は、そのグループがユーザー自身のプライマリグループなら構いません)。そうでなければ、警告を出して無視します。このファイルは、トークンの送り先や、管理コマンドが使うデータベースを決めます。一方、カレントディレクトリは誰のものでもありえます。`--env-file` で名前を指定したファイルは、常に読みます。ファイル内のエラーの扱いと、ジョブに何が届くかは、[コマンドラインの使い方](#コマンドラインの使い方)と[実行環境](#実行環境)で説明しています。

## Python 版からの変更点

| 項目 | Python 版 | この版 |
| --- | --- | --- |
| デーモン | `admin serve`(API)と `admin scheduler` の 2 プロセス、2 ユニット | `admin daemon` の 1 プロセス(`qjob.service`)と、ジョブ用の `qjob-jobs.service` |
| データベーススキーマ | 起動時に暗黙に作成 | `qjob admin migrate` だけが作成・更新。`qjob` スキーマに置く |
| `--workers` | uvicorn のワーカー数 | 廃止 |
| `admin install` | ユニット 2 つ。`--enable/--no-enable` | ユニット 2 つと logind のドロップイン。`--enable/--no-enable` は廃止。`--no-logind-config`、`--tls-cert`、`--tls-key` を追加 |
| `admin down` | 両方のサービスを止めます。ジョブも止まります | デーモンだけを止めます。ジョブは動き続けます。`--kill-jobs` を付けるとジョブも止めます |
| `admin daemon` | | `--job-cgroup`、`--state-dir`、`--tls-cert`、`--tls-key` |
| `admin set-resources` | | `--enforce-mem on\|off` |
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
| `status <id>` | | walltime、割り当てた CPU と GPU の ID、失敗理由、ピークメモリ、スクリプトも表示します |
| `status`、`submit`、`admin list-jobs` のジョブ一覧 | | 最後の列 `SCRIPT` にスクリプトの絶対パスを表示します |
| `resources` | | メモリ上限の状態と、NUMA ノードごとの表を表示します |
| `dash` | 起動時にデータベースに接続します | API だけを使います。データベースの URL は不要です |
| シェル補完 | typer の `--install-completion`。全ユーザーのジョブ ID | `qjob completions <shell>` が出力するフックが、Tab のたびに `qjob` に問い合わせます。ジョブ ID は現在のユーザーのものだけ |
| 出力 | メッセージは色なしで、`Error:` / `Warning:` で始まります。ヘルプは typer と rich で整形します | 端末では cargo と同じ配色で色付けします。対象は、ヘルプ、`error:` / `warning:` の接頭辞、`Submitted` などの成功メッセージの状態を表す語です。`NO_COLOR` と `CLICOLOR_FORCE` に従います |
| API のエラー | JSON `{"detail": ...}` | RFC 9457 の `application/problem+json`。`detail` の文言とステータスコードは同じです。ただし、`Authorization` ヘッダーがないか形式が誤っている場合は、`Not authenticated` ではなく `Invalid or missing token.` を返します |
| `PUT /resources` | | データベースに格納できない値(2147483647 を超えるもの)、1024 を超える GPU(`total_gpus` または `gpu_ids` の長さ)、8192 を超える `total_cpus` を拒否します(422)。walltime の上限が設定されていないときは、ジョブの walltime も同じように制限されます |
| API | | TLS、`/health`、`/openapi.json`(3.1)、`/docs`、`/auth/whoami` |
| 環境変数 | | `QJOB_TLS_CERT`、`QJOB_TLS_KEY`、`QJOB_CA_CERT`、`QJOB_STATE_DIR`、`QJOB_JOB_CGROUP`、`QJOB_PEER_CHECK` を追加。`QJOB_DB_POOL_ENABLED`、`QJOB_DB_MAX_OVERFLOW` は無視。デーモンの `DATABASE_URL` と `PG*` の接続用変数は、ジョブに届かなくなりました |
| CLI の env ファイル | 環境にエクスポートします(`load_dotenv`) | 読みますが、エクスポートしません。`qjob` がそこから取るのは、自分で読む変数だけで、それも実際の環境にない場合に限ります(`QJOB_*` の設定、`HOME`、ユーザー名の変数 `LOGNAME`、`USER`、`LNAME`、`USERNAME`、`XDG_STATE_HOME`、`submit` の警告に使う `TMPDIR`/`XDG_RUNTIME_DIR`)。それ以外の項目は `qjob` プロセスに影響しないので、クライアント用のプロキシや CA の変数(`HTTPS_PROXY`、`SSL_CERT_FILE` など)は、実際の環境で設定しなければなりません。デーモンは引き続き、env ファイルの項目をジョブに渡します |
| env ファイルのエラー | 解析できない行は、警告を出して読み飛ばします | 既定の `.env` では同じです。`--env-file` で指定したファイルは、全体を解析できなければなりません(`admin daemon` では終了コード 78) |
| env ファイルの構文 | python-dotenv | dotenvy。`$NAME` は波括弧がなくても展開されます(python-dotenv が展開するのは `${NAME}` だけです)。変数名は、英字でも数字でもない最初の文字の手前で終わります(`$MY_VAR` は、`$MY` のあとに `_VAR` が続くものと読まれます)。引用符で囲まない値に、空白を含めてはいけません。シングルクォートの外では、バックスラッシュは dotenvy が知っているエスケープの始まりでなければなりません。`$`、空白、バックスラッシュを含む値は、シングルクォートで囲んでください。dotenvy はそれを文字どおりに受け取り、python-dotenv も、値に `${`、`\\`、`\'` が含まれない限り文字どおりに受け取ります。シングルクォートで囲んだ値の末尾をバックスラッシュにしてはいけません(`'abc\'`)。dotenvy はそのあとの行まで項目に読み込んで、それらの行ごと拒否します。python-dotenv もこれを読めません |
| バージョン | 1.4.0 | 2.0.0 |

## 性能

`scripts/measure.sh` で、リリースビルド(`lto = "fat"`、`codegen-units = 1`)を測定しました。このスクリプトは、systemd のユニットではなく専用のデーモンを起動します。そのデーモンは `--job-cgroup` なしの非 root のデーモン(したがって cgroup の処理はありません)で、`127.0.0.1` で待ち受け、使い捨てのデータベースを使います。デーモンは、起動から 10 秒後のアイドル状態で測りました。監視プロセスは、実行中のジョブ(`sleep 60`)が 1 つある状態で、ジョブの起動から 3 秒後に測りました。`qjob status` は、そのジョブが動いている状態で 100 回続けて呼び出しました。時間は 1 回あたりの実時間の平均で、プロセスの起動から終了までを測っています(実行ファイルの起動、デーモンへの HTTP リクエスト、表の出力を含みます)。

| 測定項目 | 結果 | 目標 |
| --- | ---: | ---: |
| デーモンの常駐メモリ(RSS)、アイドル時 | 12.9 MB | 50 MB |
| 監視プロセスの常駐メモリ(RSS)、実行中のジョブ 1 つ | 6.7 MB | 5 MB |
| `qjob status`、100 回の平均 | 5.5 ms | 20 ms |

監視プロセスの RSS の目標 5 MB は、**達成できていません**。RSS は、プロセスがマップしている常駐ページをすべて数えます。これには共有の実行ファイル `qjob` のページも含まれ、すべての監視プロセス(とデーモン、CLI)は、同じファイルからこれをマップしています。ジョブが 1 つ増えたときの実際のコストは、`/proc/<pid>/smaps_rollup` から得た、次の 3 つの数値で分かります。

| プロセス | RSS | Pss | プライベート | 匿名 |
| --- | ---: | ---: | ---: | ---: |
| デーモン、アイドル時 | 12.9 MB | 10.1 MB | 10.1 MB | 2.6 MB |
| 監視プロセス、実行中のジョブ 1 つ | 6.7 MB | 2.6 MB | 0.8 MB | 0.7 MB |
| 監視プロセス、実行中のジョブ 2 つ | 6.7 MB | 2.0 MB | 0.8 MB | 0.7 MB |

Pss(proportional set size)は、共有ページをそれぞれ、そのページをマップしているプロセスの数で割って数えます。したがって、マシンのメモリのうち、そのプロセスが占める分を表します。2 つ目の監視プロセスが起動すると、1 つ目の監視プロセスの Pss は 2.6 MB から 2.0 MB に下がりました。プライベートメモリ(private clean と private dirty のページの和)は、そのプロセスだけが終了したときに解放される量です。匿名メモリは、そのプロセス自身のヒープとスタックです。したがって、実行中のジョブが 1 つ増えるごとのコストは、ほかのどのプロセスとも共有しない 1 MB 未満のメモリと、共通のページの分担分です。目標には届きませんが、監視プロセスは単一の実行ファイル `qjob` の一部のままにしています。小さな別の実行ファイルに分けても、減るのはすべての監視プロセスが共有するページだけで、その量は実行中のジョブの数によらず合計で数 MB です。しかも、インストールと更新が複雑になります。

測定を繰り返すには、`cargo build --release && scripts/dev-env.sh scripts/measure.sh` を実行します。このスクリプトは、インストール済みの qjob にもポート 8000 にも触れず、終了時にデータベースと一時ファイルを削除します。

## 運用上の注意と制限

- qjob は単一ノードのスケジューラです。複数のマシンにまたがるスケジューリングはしません。
- ジョブ用 cgroup がない場合(開発時のように、`--job-cgroup` なしでデーモンを起動した場合)は、メモリ上限も cgroup による後片付けもありません。ジョブの子プロセスが `setsid` を呼ぶと、ジョブの終了時に捕捉されません。
- GPU の割り当ては `CUDA_VISIBLE_DEVICES` で行います。qjob は GPU メモリの上限を強制せず、割り当てられていない GPU をプロセスが開くことも防ぎません。
- CPU は固定します(`cpuset`、CPU アフィニティ)が、CPU 時間はクォータで制限しません。
- バックフィルに使う予約ウィンドウは CPU、GPU、メモリの数から見積もり、連続する GPU ID という条件は無視します。そのため見積もりは、詰まったジョブが実際に起動できる時刻より早くなることはあっても、遅くなることはありません。同じスケジューリングで先に起動したジョブ、まだ起動済みとして記録されていないジョブ、`cancelling` のジョブは、資源の解放として数えます。`cancelling` のジョブはすぐに資源を解放し、それ以外のジョブは walltime の経過後に解放するものとします。この見積もりが詰まったジョブの起動時刻の下限になり、したがってバックフィルが詰まったジョブを遅らせないのは、すべてのジョブが見積もりの想定する時刻に資源を解放する場合だけです。walltime のあるジョブの場合、その時刻は walltime が尽きる時刻です。walltime のない実行中のジョブは、`cancelling` でない限り、資源を決して解放しないものと想定します。そのため、それらの資源なしでは詰まったジョブが収まらない場合は見積もりができず、詰まったジョブより後ろのジョブは何も起動されません。
- ジョブのログは、投入したスクリプトと同じディレクトリに書き込まれます。そのディレクトリが永続的で、ユーザーが書き込めることを確かめてください。
- 投入するスクリプトのパスは、サーバーのホスト上で意味をなすものでなければなりません。qjob はスクリプトの内容をアップロードしません。
- 現在のところ、各ユーザーが持てる有効な API トークンは 1 つまでです。
- トークンがユーザーに結び付くのは、デーモンのあるホスト上のクライアントについてだけです([トークンと接続元のユーザー](#トークンと接続元のユーザー)を参照)。トークンを失効させるコマンドはなく、トークンに期限もありません。失効させるには、テーブル `qjob.tokens` からその行を削除します。

## 文書と検査

- `docs/smoke-test.ja.md`: 実際のホストで root が必要な検査(ユニットのインストール、再起動、cgroup による制限、ログアウト)の手順。
- `docs/python-test-map.md`: Python 版の各テストが、この版のどのテストに対応するか。
- `scripts/check.sh` は、開発用の専用データベースを使って、フォーマット、lint、全テストを実行します。`scripts/test-cgroup.sh` は、ユーザーのサービスマネージャの一時ユニットの中で、cgroup のテストを実行します。`scripts/test-root-docker.sh` は、root でしか動かないテストのうち、ネットワークもホストの cgroup も要らないものを、コンテナの中で実行します。

## Claude Code スキル

`skills/qjob/SKILL.md` は、Claude Code 用のスキルです。長時間の処理や GPU を使う処理を直接起動せず、キューを通して実行するよう Claude に教えます。内容は、ジョブスクリプトの書き方、投入のしかた、経過の追い方、失敗の読み解き方です。使うには、ディレクトリ `skills/qjob` を `~/.claude/skills/qjob`(1 人のユーザー用)か、プロジェクトの `.claude/skills/qjob` にコピーします。このスキルは qjob 2.x を対象としています。

## 最小限の例

`train.sh` を作成します。

```bash
#!/usr/bin/env bash
#QJOB --name example
#QJOB --cpus 2 --gpus 1
#QJOB --mem 8G --walltime 00:30:00 --priority normal

set -euo pipefail

echo "job id: ${QJOB_JOB_ID}"
echo "visible GPUs: ${CUDA_VISIBLE_DEVICES}"
python train.py
```

投入して、状況を確認します。

```bash
qjob submit train.sh
qjob status
qjob log <job_id>
```
