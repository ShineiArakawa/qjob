# インストールと初期設定

[ドキュメントの目次](index.ja.md) · English: [installation.md](installation.md)

このページでは、何もないサーバーに qjob を入れて動かすまでの手順を説明します。実行ファイルをビルドし、PostgreSQL のデータベースを用意し、`qjob admin` のコマンドを 5 つ実行します。Python 版から移行する場合は、先に[Python 版からの移行](migrating-from-python.ja.md)を読んでください。

## 必要なもの

- systemd と cgroup v2 を備えた Linux 5.4 以降。すべての機能を使うには、cgroup v2 だけを使うホスト(unified 階層)が必要です。コントローラを cgroup v1 が持っているホストでは、[cgroup v1 を使うホスト](#cgroup-v1-を使うホスト)に書いた制限付きで動きます。
- PostgreSQL。
- qjob をビルドするための Rust ツールチェーン。[rustup](https://rustup.rs) を使っていれば、`rust-toolchain.toml` に書かれた版が自動で入ります。実行時に必要なものは、ほかにありません。
- ジョブを投入した OS ユーザーとして実行する場合は、デーモンの root 権限。root なしで起動したデーモンは、すべてのジョブを自分と同じユーザーで実行します。

## cgroup v1 を使うホスト

Ubuntu 20.04 のような古いディストリビューションでは、systemd が hybrid 構成で動いています。この構成では、cgroup v2 は `/sys/fs/cgroup/unified` にマウントされ、プロセスの追跡だけに使われます。コントローラは cgroup v1 が持っています。このようなホストでは `stat -fc %T /sys/fs/cgroup` が `tmpfs` を表示します。cgroup v2 だけを使うホストでは `cgroup2fs` を表示します。

qjob は cgroup v1 を使いません。hybrid 構成のホストでは、次の制限付きで動きます。

- **メモリ上限がありません。** `--mem` はスケジューリングには使われますが、強制はされません。理由 `oom` で終わるジョブはなく、ピークメモリも記録されません。`qjob resources` は上限が効いていないことを表示し、`--enforce-mem on` は拒否されます。設定が on のままだと、デーモンは起動のたびにエラーをログに出します。`qjob admin set-resources --enforce-mem off` を実行すると、上限なしで動かすことが設定に残ります。
- **CPU の固定は CPU アフィニティだけです。** `cpuset` は使われません。ジョブは自分のアフィニティを変えられます。

それ以外は、cgroup v2 だけを使うホストと同じように動きます。各ジョブは `qjob-jobs.service` の下の専用の cgroup で動き、デーモンを再起動してもジョブは動き続けます。ジョブが終わるときには、ジョブのセッションを抜けたものも含めて、そのジョブのすべてのプロセスが kill されます。

`qjob admin install` は cgroup v2 のマウント先を調べ、そのパスを `qjob.service` に書き込み、足りないコントローラを警告で知らせます。上限を使うには、ホストを cgroup v2 だけで起動する必要があります(カーネルパラメータ `systemd.unified_cgroup_hierarchy=1`)。その場合は、コンテナランタイムなど、そのホストで cgroup を使うほかのソフトウェアも、cgroup v2 に対応していなければなりません。構成を変えたあとは、`qjob admin install` をもう一度実行してください。ジョブ用 cgroup のパスがマウント先とともに変わるためです。なお、5.14 より前のカーネルで qjob の動作を確かめたのは、hybrid 構成だけです。

古いシステムでは、ほかに次の 2 点が異なります。どちらもジョブへの制限にはなりません。

- Linux 5.14 より前には `cgroup.kill` がありません。qjob は、ジョブの cgroup を凍結し、その中の各プロセスに SIGKILL を送ってから、凍結を解きます。
- systemd 253 より前では、`systemctl reload systemd-logind` が使えません。`qjob admin install` は、代わりに systemd-logind へ SIGHUP を送ります。systemd-logind は、SIGHUP を受けると設定を読み直します。

## ビルドとインストール

```bash
git clone https://github.com/ShineiArakawa/qjob.git
cd qjob
cargo install --locked --path crates/qjob-cli
```

`cargo install` は実行ファイルを `~/.cargo/bin` に置きます。`qjob admin install` は、自分を実行した実行ファイルの絶対パスを systemd ユニットに書き込みます。そのため、先に実行ファイルを `/usr/local/bin` など root が実行できる場所へコピーしてください。

```bash
sudo install -m 0755 ~/.cargo/bin/qjob /usr/local/bin/qjob
```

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

上のコマンドは、既存の `/srv/qjob` のパーミッションを変えず、既存の `/srv/qjob/.env` にも手を付けません。既存のファイルについては、読めるのが root だけであることと、`QJOB_DB_URL` が書かれていることを確認してください。

qjob はテーブルを専用のスキーマ `qjob` に置き、暗黙には何も作りません。スキーマの作成と更新は `qjob admin migrate` だけが行います。

```bash
qjob admin migrate --check    # 何も変更しない。接続、CREATE 権限、未適用のマイグレーションを報告する
qjob admin migrate            # 適用する内容を表示し、確認を求める(--yes で省略)
```

`migrate` は、何かを適用する前にスケジューラのロックを取ります。そのため、デーモンがデータベースを使っている間は実行を拒否します。データベースのパスワードを表示することはありません。デーモンと `admin create-token` はマイグレーションを行いません。スキーマが古いか未知の場合は、`qjob admin migrate` を案内するメッセージを出して停止します。

## 初期設定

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

- `qjob.service`: デーモンです。`qjob admin daemon --job-cgroup /sys/fs/cgroup/system.slice/qjob-jobs.service ...` を実行し、失敗したら再起動し、2 つ目のユニットを必要とします。このパスは、ホストの cgroup v2 階層の中での、ジョブ用ユニットの場所です。[cgroup v1 を使うホスト](#cgroup-v1-を使うホスト)では、`/sys/fs/cgroup/unified` で始まります。
- `qjob-jobs.service`: ジョブの入れ物です。`qjob internal hold` を実行します。これは、ユニットとその委譲された cgroup を保つだけのプロセスです。すべてのジョブは、このユニットの下の cgroup で動きます。

あわせて、systemd-logind 用に `RemoveIPC=no` を設定するドロップインを書き([ログアウトと一時ファイル](administration.ja.md#ログアウトと一時ファイル)を参照)、systemd を再読み込みし、ホストの起動時に `qjob.service` が起動するよう有効にします。`--no-logind-config` を付けると logind の部分を省きます。`--env-file` のパスは絶対パスに直してユニットに書き込まれるので、`QJOB_DB_URL` などの変数がデーモンに読み込まれます。デーモンのオプションもユニットに固定できます。

```bash
sudo qjob admin install --env-file /srv/qjob/.env \
  --host 127.0.0.1 --port 8000 --log-level info \
  --poll-interval 30 --max-workers 64 \
  --tls-cert /srv/qjob/tls/cert.pem --tls-key /srv/qjob/tls/key.pem
```

Python 版のユニット(`qjob-server.service`、`qjob-scheduler.service`)が存在する間は、`qjob admin install` は実行を拒否します。[Python 版からの移行](migrating-from-python.ja.md)を参照してください。結果は `systemctl cat qjob.service qjob-jobs.service` で確認できます。

**待ち受けアドレスについての注意:** デーモンは既定で `127.0.0.1:8000` で待ち受けます。利用者が同じホストで qjob を使う単一ノードの構成では、これが適切です。ローカル以外のインターフェースで待ち受ける場合は、サービスを適切なネットワークのセキュリティ境界の内側に置き、TLS を使ってください([TLS](administration.ja.md#tls) を参照)。

### 3. デーモンの起動

```bash
sudo qjob admin up
```

これで `qjob.service` が起動し、それとともに `qjob-jobs.service` も起動します。デーモンの停止については、[デーモンとジョブと再起動](administration.ja.md#デーモンとジョブと再起動)を参照してください。ユニット(新旧とも)と logind のドロップインを削除するには、次を実行します。

```bash
sudo qjob admin uninstall
```

`qjob-jobs.service` が動いている場合、`uninstall` は確認を求めます。これを止めると実行中のジョブが終了するためです(`--yes` で確認を省きます)。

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

複数 GPU のジョブは、連続する GPU ID にだけ配置されます([GPU の配置](scheduling.ja.md#gpu-の配置)を参照)。そのため、設定した ID に欠番があると、複数 GPU のジョブが要求できる GPU の数は、連続する ID の最長区間の長さまでに限られます。それより多くの GPU を要求したジョブは、投入時に拒否されます。たとえば `0,2,5` では連続する ID の組が 1 つもないので、ジョブは GPU を 2 枚以上要求できません。`0,1,2,5` なら 3 枚まで要求できます。

GPU ID は、列挙した順ではなく昇順で扱われます。`CUDA_VISIBLE_DEVICES` も、qjob が報告する空き GPU ID も、常に昇順です。管理者が入力した順のまま表示されるのは、`qjob resources` の `GPU IDs` 行、`qjob admin set-resources` の出力(同じ表を表示します)、API の `gpu_ids` フィールドの 3 か所です。

ジョブ 1 件あたりの walltime の上限も設定できます。

```bash
qjob admin set-resources --max-walltime 24:00:00
```

walltime の上限を設定すると、walltime を明示せずに投入されたジョブはその上限を引き継ぎます。上限より長い walltime を要求したジョブは拒否されます。

ジョブのメモリ上限は、`--enforce-mem on|off` で切り替えられます([メモリ上限](job-lifecycle.ja.md#メモリ上限)を参照)。変更は、それ以降に起動するジョブに効きます。

予約を作成できる人と、その予約の大きさと長さの上限は、`--reservation-mode`、`--reservation-max-gpus`、`--reservation-max-time` で設定します([予約できる人](reservations.ja.md#予約できる人)を参照)。予約がある間は、予約が持っている GPU ID か CPU ID を管理対象から外す変更と、`--mem` を予約のメモリの合計より小さくする変更は拒否され、妨げになっている予約の名前が示されます。

## 実行ファイルの更新

実行中の実行ファイルは、`cp` でその場に上書きできません("Text file busy")。インストール済みのファイルは coreutils の `install` コマンドで置き換え、デーモンを再起動してください。`install` は新しいファイルを書いてから、古いファイルの上に rename します。

```bash
sudo install -m 0755 target/release/qjob /usr/local/bin/qjob
sudo systemctl restart qjob
```

`qjob.service` を再起動しても、実行中のジョブには影響しません([デーモンとジョブと再起動](administration.ja.md#デーモンとジョブと再起動)を参照)。それより前に起動した監視プロセスは、担当するジョブが終わるまで古い実行ファイルのまま動き続けます。実行ファイルのパスが変わった場合は、ユニットに新しいパスが書かれるよう、`qjob admin install` をもう一度実行してください。
