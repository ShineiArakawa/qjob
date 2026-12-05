# 実機でのスモークテスト

English: [smoke-test.md](smoke-test.md)

実機で root 権限を必要とする確認の手順です。対象は、権限降格、`cpuset`、システムユニット、再起動、保持プロセスが死んだあとの復旧、2 人のユーザーの間の予約、logind、SSH ログアウトです。開発環境には root 権限がないため、これらは自動テストでは確かめられません。各ステップに、コピーして実行するコマンドと、期待される結果を示します。

> **警告: この手順の大部分はシステムを変更します。**
>
> - **パート A**(ステップ 1–3)は、何もインストールせず、何も変更しません。インストール済みのサービスとそのユニット、本番のデータベースにも触れません。ただし、次のものを起動・作成します。root でテストを実行するコンテナ(ステップ 1)、ホスト上で root として実行するテスト一式(ステップ 2)、cgroup を委譲したシステムの一時ユニット `qjob-smoke-cgroup.service` と、テストが作成して削除する `qjob-test-jobs-root-*` という名前のユニット(ステップ 3)、専用のデータベースを持ち、テスト用データベースを作成・削除する使い捨ての PostgreSQL ロールです。テストは root とユーザー `nobody` のプロセスを起動します。ホストが空いているときに実行してください。
> - **パート B**(ステップ 4–15)は、systemd のユニットをインストールし、systemd-logind のドロップインを書き込み、サービスを起動・停止し、制限を設定します。**Python 版のユニット(`qjob-server.service`、`qjob-scheduler.service`)が存在する間は、`qjob admin install` は実行を拒否します。そして、`qjob admin uninstall` はそれらのユニットを削除します。したがって、Python 版が稼働しているホストでパート B を実行すると、本番の qjob の運用が止まります。また、Python 版のスケジューラを停止すると、実行中のジョブは終了させられます。** パート B は、計画した保守時間の中で、実行中のジョブも待機中のジョブもないときにだけ実施してください。実施する前に、末尾の「Python 版への切り戻し」を読んでください。
> - パート B では、本番のデータに触れないよう、ステップが許す限りテスト用データベースとテスト用ポート(8100)を使います。ただし、ユニット、logind のドロップイン、cgroup はシステム全体に効くもので、本番と切り離せません。
> - ステップ 5–14 には 2 つ目の端末が必要です。ステップ 5 以降は、自分のシェルとテスト用アカウントのシェルを並べて開いておきます(ステップ 11 と 12 では両方を使います)。ステップ 12 には、2 つ目のテスト用アカウントのシェルのために、3 つ目の端末が必要です。ステップ 14 には、テスト用アカウントとしてホストに SSH でログインできることが必要です。ステップ 15 で、パート B がインストールしたものを削除します。

前提条件: `jq`、`curl`、`docker`(ステップ 1 だけ)、`systemd-run`、`busctl`、`loginctl`、`pgrep`、`ssh`(ステップ 14 用。テスト用アカウントへの自分の公開鍵は、アカウントを作成したあと、ステップ 4 でインストールします)、`sudo`、Rust ツールチェーン、`sudo -u postgres` で `psql` を実行できる PostgreSQL。

以下での約束事: `qjobsmoke` は**ステップ 4 で作成する専用のテスト用アカウント**です(実在の利用者ではありません。ステップ 5 でこのアカウントのトークンファイルを上書きするためです)。このアカウントでジョブを投入します。`qjobsmoke2` は、同じときに作成する 2 つ目のテスト用アカウントで、ステップ 12 の予約に使います。`/srv/qjob` は永続的なディレクトリ(`/tmp` ではない)、`qjob_smoke` はテスト用データベース、`QJOB` はテスト対象の実行ファイルです。

```bash
cd /path/to/qjob                      # Rust 版のチェックアウト
cargo build --release
export QJOB=/usr/local/bin/qjob       # パート B がインストールする場所
```

---

## パート A. root 専用の自動テスト(システムを変更しない)

### 1. ネットワークもホストの cgroup も必要としない root 専用のテスト

```bash
scripts/test-root-docker.sh
```

このスクリプトは、テスト用の実行ファイルをビルドしてから、`--network none` のコンテナの中で 3 つのグループを root として実行します。`credentials_are_dropped`(qjob-spawn)、トークンファイルを扱う `root_` のテスト(qjob)、`runs_as_a_numeric_identity`(supervise)の 3 つです。Docker と、ローカルにあるイメージ `ubuntu:26.04` が必要です。

期待される結果: 最後の集計が次のように終わります。

```text
== Summary (ubuntu:26.04, as root, --network none)
qjob-spawn credentials_are_dropped         1 passed, 0 failed, exit 0: ok
qjob root_ (token files)                   3 passed, 0 failed, exit 0: ok
supervise runs_as_a_numeric_identity       1 passed, 0 failed, exit 0: ok
all groups passed
```

終了ステータスは 0 です。テストが 1 つでも失敗した場合や、テストを 1 つも実行しないグループがあった場合、このコマンドは失敗します。

### 2. `requires root` の印が付いたすべてのテスト(ホスト上で実行)

データベースを使うテストには、データベースを作成できる PostgreSQL ロールが必要です。`sqlx::test` は、テストごとにデータベースを 1 つ作成し、削除します。その管理情報(スキーマ `_sqlx_test`)は `DATABASE_URL` が指すデータベースに置かれます。ロールは `postgres` にスキーマを作れないので、ロール専用のデータベースが必要です。使い捨てのロールとそのデータベースを作成してください(本番のロールは決して使わないでください)。名前がすでに使われていれば、次の確認で止まります。

```bash
if sudo -u postgres psql -tAc "SELECT 1 FROM pg_roles WHERE rolname = 'qjobtest' UNION ALL SELECT 1 FROM pg_database WHERE datname = 'qjobtest'" | grep -q 1; then
  echo "STOP: a PostgreSQL role or database qjobtest already exists; do not continue (the end of Part A would drop it). Choose another name everywhere." >&2
else
  sudo -u postgres psql -v ON_ERROR_STOP=1 \
    -c "CREATE ROLE qjobtest LOGIN CREATEDB PASSWORD 'testpass'" \
    -c "COMMENT ON ROLE qjobtest IS 'qjob-smoke-test'" \
    -c "CREATE DATABASE qjobtest OWNER qjobtest" \
    -c "COMMENT ON DATABASE qjobtest IS 'qjob-smoke-test'" && echo "created qjobtest"
fi
export DATABASE_URL=postgres://qjobtest:testpass@127.0.0.1:5432/qjobtest
```

`STOP` と表示された場合は、ここで中止し、これ以降のコマンドを一切実行しないでください。ロールとデータベースに付けたコメントは、この手順で作成したことを示す印です。パート A の最後では、この印のあるロールだけを、そのデータベースとともに削除します。

root では何もビルドしないよう、ビルドは自分のユーザーで行い、そのあと root で実行します。どちらのコマンドも、同じ変数を引き継ぐ `sudo` を通すので、ビルドは root と同じ環境で行われます。こうしないと、ビルドスクリプトが監視していて `sudo` が落とす変数(たとえば `aws-lc-sys` が監視する `PKG_CONFIG_PATH`)のせいで、root が再コンパイルし、`target/` に root 所有のファイルを残します。ユーザーマネージャの中で実行する 7 つの cgroup テスト(`scripts/test-cgroup.sh`)と、root で実行する 2 つの cgroup テスト(ステップ 3)は、ここでは飛ばします。

```bash
export SQLX_OFFLINE=true RUSTUP_HOME=${RUSTUP_HOME:-$HOME/.rustup} CARGO_HOME=${CARGO_HOME:-$HOME/.cargo}
KEEP=DATABASE_URL,SQLX_OFFLINE,PATH,RUSTUP_HOME,CARGO_HOME,CARGO_TARGET_DIR
sudo --preserve-env=$KEEP -u "$USER" env HOME="$HOME" cargo test --workspace --no-run
git status --short target | head -n 1                 # target/ は無視対象。コミットするものはない
sudo --preserve-env=$KEEP env HOME="$HOME" CARGO_NET_OFFLINE=true \
  cargo test --workspace -- --ignored \
  --skip holder_moves_into_subgroup --skip memory_limit_kills_the_job \
  --skip peak_memory_is_recorded --skip page_cache_does_not_inflate_the_peak \
  --skip escaped_processes_are_killed --skip limits_survive_daemon_restart \
  --skip stopping_the_jobs_unit_terminates_jobs \
  --skip cpuset_is_applied --skip job_runs_as_its_owner
find target ! -user "$USER" | head -n 3               # 何も出力されないこと(root 所有のものがない)
```

期待される結果: root での実行は何もコンパイルしません(`Compiling` 行が出ない)。どの `test result:` 行も `ok` で、`0 failed` です。また、成功したテストの中に次のテストが含まれています: `credentials_are_dropped`、`runs_as_a_numeric_identity`、`root_writes_the_file_as_the_account`、`root_does_not_follow_a_planted_symlink_into_root_territory`、`root_does_not_write_through_a_symlinked_token_file`。`find` がパスを表示した場合は、`sudo chown -R "$USER": target` で所有者を戻し、root での実行の `Compiling` 行を報告してください。

### 3. root で実行する 2 つの cgroup テスト

`cpuset_is_applied`(ジョブの `cpuset.cpus` が割り当てた CPU と一致する)と `job_runs_as_its_owner`(ジョブが投入者のユーザーとして動き、そのログが投入者の所有になる)は、システムマネージャの、cgroup を委譲したユニットの中で、root として実行しなければなりません。テスト用の実行ファイルを自分のユーザーでビルドし、一時ユニットの中で実行します。

```bash
BIN=$(SQLX_OFFLINE=true cargo test -p qjob --test cgroup --no-run --message-format=json 2>/dev/null |
  jq -r 'select(.reason == "compiler-artifact" and .profile.test == true and .target.name == "cgroup") | .executable')
sudo --preserve-env=DATABASE_URL systemd-run --wait --collect --pipe --quiet --same-dir \
  --unit qjob-smoke-cgroup -p Delegate=yes -p RuntimeMaxSec=300 \
  -E DATABASE_URL -E SQLX_OFFLINE=true \
  "$BIN" --ignored --exact cpuset_is_applied job_runs_as_its_owner --test-threads 1
```

期待される結果: `test result: ok. 2 passed; 0 failed; ...` と表示され、終了ステータスは 0 です。テストは `qjob-test-jobs-root-*` という名前のユニットを自分で作成します。テストの終了後に `systemctl list-units 'qjob-test-*'` を実行しても、そのユニットは 1 つも表示されません。

パート A を終え、ロールとそのデータベースがもう不要になったら、それらを削除します。ロールが所有するデータベースは、どれもステップ 2 かテストが作成したものです。`qjobtest` と、失敗したテストが残した `_sqlx_test_*` がこれにあたります。

```bash
if sudo -u postgres psql -tAc "SELECT shobj_description(oid, 'pg_authid') FROM pg_roles WHERE rolname = 'qjobtest'" | grep -qx qjob-smoke-test; then
  for db in $(sudo -u postgres psql -tAc "SELECT datname FROM pg_database WHERE datdba = 'qjobtest'::regrole"); do
    sudo -u postgres dropdb "$db" && echo "dropped database $db"
  done
  sudo -u postgres psql -c "DROP OWNED BY qjobtest" -c "DROP ROLE qjobtest"
else
  echo "qjobtest was not created by step 2 of this procedure: not dropped" >&2
fi
unset DATABASE_URL KEEP
```

期待される結果: `dropped database qjobtest`(残っていた `_sqlx_test_*` があれば、それぞれ 1 行ずつ)、`DROP OWNED`、`DROP ROLE` が表示されます。そのあと `sudo -u postgres psql -tAc "SELECT count(*) FROM pg_roles WHERE rolname = 'qjobtest'"` を実行すると、`0` が表示されます。

---

## パート B. インストールしたシステム(システムを変更する)

始める前に、実行中のジョブも待機中のジョブもないこと、本番のデータベースのバックアップ(`pg_dump`)を取ってあること、「Python 版への切り戻し」を読んであることを確かめてください。自分のシェルには、この文書の最初のブロックの設定(チェックアウトをカレントディレクトリにしてあること、`QJOB`)が必要です。新しいシェルでパート B を始める場合は、先にそのブロックをもう一度実行してください。

### 4. テスト用データベースとマイグレーション

まず、専用のテスト用アカウントを 2 つ作成します(どちらかの名前がすでに使われていれば、確認で止まります)。次に、テスト用データベースと、そのための env ファイルを作成します。デーモンがこのファイルを読むので、`QJOB_ADMIN_USERS` にはこのテストの管理者を指定します。

```bash
if id qjobsmoke >/dev/null 2>&1 || id qjobsmoke2 >/dev/null 2>&1; then
  echo "STOP: the account qjobsmoke or qjobsmoke2 already exists; do not continue (step 15 would remove it). Choose other names everywhere." >&2
else
  sudo useradd -m -s /bin/bash -c qjob-smoke-test-account qjobsmoke && echo "created qjobsmoke"
  sudo useradd -m -s /bin/bash -c qjob-smoke-test-account qjobsmoke2 && echo "created qjobsmoke2"
fi
```

`STOP` と表示された場合は、ここで中止し、これ以降のコマンドを一切実行しないでください。そうでなければ、`created qjobsmoke` と `created qjobsmoke2` が表示されています。アカウントのコメント欄が、この手順で作成したことを示す印になります。ステップ 15 では、この印のあるアカウントだけを削除します。

ステップ 14 の SSH ログインに使うため、ここで qjobsmoke に自分の SSH 公開鍵をインストールします(`/path/to/your_key.pub` は、このホスト上にある自分の公開鍵ファイルに置き換えます)。ステップ 15 と同じく、この印のあるアカウントにだけインストールします。

```bash
if getent passwd qjobsmoke | grep -q ':qjob-smoke-test-account:'; then
  sudo install -d -m 0700 -o qjobsmoke -g "$(id -gn qjobsmoke)" ~qjobsmoke/.ssh
  sudo install -m 0600 -o qjobsmoke -g "$(id -gn qjobsmoke)" /path/to/your_key.pub ~qjobsmoke/.ssh/authorized_keys
else
  echo "qjobsmoke was not created by step 4 of this procedure: no key installed" >&2
fi
```

続いて、同じ種類の確認をしたうえで、テスト用のロールとデータベース、テスト用ディレクトリを用意します。

```bash
if sudo -u postgres psql -tAc "SELECT 1 FROM pg_roles WHERE rolname = 'qjob_smoke' UNION ALL SELECT 1 FROM pg_database WHERE datname = 'qjob_smoke'" | grep -q 1; then
  echo "STOP: a PostgreSQL role or database qjob_smoke already exists; do not continue (step 15 would drop it)." >&2
elif sudo test -e /srv/qjob/smoke -o -e /srv/qjob/smoke.env; then
  echo "STOP: /srv/qjob/smoke or /srv/qjob/smoke.env already exists; do not continue (step 15 would remove it)." >&2
else
  sudo -u postgres psql -v ON_ERROR_STOP=1 \
    -c "CREATE ROLE qjob_smoke LOGIN PASSWORD 'smokepass'" \
    -c "COMMENT ON ROLE qjob_smoke IS 'qjob-smoke-test'" \
    -c "CREATE DATABASE qjob_smoke OWNER qjob_smoke" \
    -c "COMMENT ON DATABASE qjob_smoke IS 'qjob-smoke-test'" && echo "created qjob_smoke"
fi
```

`STOP` と表示された場合は、ここで中止し、これ以降のコマンドを一切実行しないでください。そうでなければ、`created qjob_smoke` と表示されています。ロールとデータベースに付けたコメントは、この手順で作成したことを示す印です。ステップ 15 では、この印のあるものだけを削除します。`/srv/qjob` がすでにあれば、そのまま使います(パーミッションは変更しません)。

```bash
sudo mkdir -p /srv/qjob
sudo install -d -m 0755 -o qjobsmoke -g "$(id -gn qjobsmoke)" /srv/qjob/smoke
sudo install -m 0600 /dev/null /srv/qjob/smoke.env
sudo tee /srv/qjob/smoke.env >/dev/null <<'EOF'
QJOB_DB_URL=postgresql://qjob_smoke:smokepass@127.0.0.1:5432/qjob_smoke
QJOB_ADMIN_USERS=qjobsmoke
EOF
sudo install -m 0755 target/release/qjob "$QJOB"
```

確認してから、マイグレーションを適用します。

```bash
sudo "$QJOB" --env-file /srv/qjob/smoke.env admin migrate --check
sudo "$QJOB" --env-file /srv/qjob/smoke.env admin migrate
```

`--check` で期待される結果: ホストとデータベース名を示し、パスワードを含まない `Database:` 行、`CREATE privilege: yes`、`Pending migrations (N):` の一覧が表示されます。終了ステータスは 0 です。何も作成されません(もう一度 `--check` を実行すると、同じマイグレーションが一覧に出ます)。`migrate` で期待される結果: 同じ一覧と、`Apply these migrations? [y/N]` という問いが表示され、`y` と答えると `Applied N migration(s).` と表示されます。3 回目の実行(`migrate --check`)では、`The schema is up to date.` と表示されます。

### 5. インストール、起動、トークン、資源

Python 版のユニットがあると、`install` はそのユニットの名前を挙げ、先に `qjob admin uninstall` を実行するよう案内するメッセージを出して止まります。ここが、保守時間の中で後戻りできなくなる地点です。アンインストールすると Python 版のユニットが削除され、そのジョブも止まります。

```bash
sudo "$QJOB" admin uninstall           # Python 版のユニットがあるときだけ。y と答える
sudo "$QJOB" admin install --env-file /srv/qjob/smoke.env --port 8100 --poll-interval 2
systemctl cat qjob.service qjob-jobs.service
sudo "$QJOB" admin up
sudo "$QJOB" --env-file /srv/qjob/smoke.env admin create-token qjobsmoke
```

ここから先は、シェルを 2 つ使い分けます。1 つは自分のシェルで、`sudo` で始まるコマンドに使います。もう 1 つは qjobsmoke のシェルで、このテストの `qjob` コマンドに使います。qjobsmoke はこのテストの管理者です(`QJOB_ADMIN_USERS`)。qjobsmoke には `sudo` の権限は要りません。以下の各コードブロックには、2 つのうちどちらのシェルで実行するかを示します。一方のシェルで設定した変数は、もう一方のシェルにはありません。2 つ目の端末で qjobsmoke のシェルを開き、以降のステップでも開いたままにしておきます。

```bash
sudo -u qjobsmoke -H bash --login
export QJOB_API_URL=http://127.0.0.1:8100
export QJOB=/usr/local/bin/qjob
cd /srv/qjob/smoke
$QJOB admin set-resources --cpus 8 --gpus 2 --mem 16G --max-walltime 01:00:00
```

`--cpus`、`--gpus`、`--mem` はホストに合わせて変えてください(以降のステップでは CPU が 4 つ以上必要です)。`--cpus` には、ホストにある CPU の数を超える値を指定してはいけません。

期待される結果:

- `install` は、`Written /etc/systemd/system/qjob-jobs.service`、`Written /etc/systemd/system/qjob.service`、`Written /etc/systemd/logind.conf.d/50-qjob.conf`、`Reloaded systemd daemon.`、`RemoveIPC=no` についての行、`Service enabled (will start on boot).` を表示します。
- `systemctl cat` は、`Type=notify`、`ExecStart=/usr/local/bin/qjob internal hold`、`Delegate=yes`、`OOMPolicy=continue`、`OOMScoreAdjust=-1000` を含む `qjob-jobs.service` と、`Requires=qjob-jobs.service`、`ExecStart=/usr/local/bin/qjob --env-file /srv/qjob/smoke.env admin daemon --job-cgroup /sys/fs/cgroup/system.slice/qjob-jobs.service --host 127.0.0.1 --port 8100 ...`、`Restart=on-failure`、`RestartPreventExitStatus=78`、`KillMode=mixed`、`StateDirectory=qjob` を含む `qjob.service` を表示します。
- `up` は `qjob started.` を表示します。`systemctl is-active qjob.service qjob-jobs.service` は `active` を 2 回表示します。`sudo systemctl status qjob` には、`0 running, 0 queued` のような `Status:` 行が表示されます。
- `create-token` は、`Token for qjobsmoke: ...` と、qjobsmoke の `~/.config/qjob/token` を保存先とする `Token saved to` の行を表示します。このファイルの所有者は qjobsmoke です。
- `set-resources` は `Resources updated.` と表を表示します。表の `Memory limit` 行は `on` です(`on (not enforced: ...)` ではありません)。

テスト用アカウントのシェルで、次を実行します。

```bash
$QJOB resources
```

自分のシェルで、次を実行します。

```bash
sudo journalctl -u qjob --since "5 min ago" --no-pager | tail -n 20
```

期待される結果: `ERROR` 行は 1 つもありません。ジョブ用 cgroup に `cpuset` がない場合は、警告が出ることがあります。その場合、ステップ 6 のうち `cpuset:` の確認だけは当てはまりません(ステップ 6 のほかの確認は行います)。また、以降のステップでの `cpuset.cpus` の確認は飛ばします。

### 6. ジョブが割り当てどおりの CPU、GPU、ユーザーで動く

テスト用アカウントのシェルで、次を実行します。

```bash
cat > assign.sh <<'EOF'
#!/usr/bin/env bash
#QJOB --name assign --cpus 2 --gpus 1 --mem 512M
id
nproc
echo "cpuset: $(cat /sys/fs/cgroup$(cut -d: -f3 /proc/self/cgroup)/cpuset.cpus.effective)"
echo "CUDA_VISIBLE_DEVICES=$CUDA_VISIBLE_DEVICES"
echo "CUDA_DEVICE_ORDER=$CUDA_DEVICE_ORDER"
sleep 5
EOF
$QJOB submit assign.sh
```

`Submitted job <id>` に表示されるジョブ ID を控え、ジョブが終わるまで待ってから、同じシェルで次を実行します。

```bash
JOB=<id>
$QJOB status $JOB
$QJOB log $JOB
```

期待される結果:

- `status` は、項目ごとに `label : value` の形の行を 1 行ずつ表示します。ラベルは 12 文字の幅にそろえられています。その中に `Status       : done`、`CPUs         : 2 (IDs a,b)`、`GPUs         : 1 (IDs g)`、`Memory       : 512 MB` の行と、`Peak memory  : <n> MB` の行があります(ジョブが短いので、一度も採取されなかった場合は `Peak memory` の行がないことがあります)。
- ログには次の行が出ます: qjobsmoke のグループを含む `uid=<qjobsmoke's uid>(qjobsmoke) gid=...`(root ではない)、`nproc` の結果の `2`、`status` の CPU とちょうど同じ CPU を挙げる `cpuset:` 行(例: `4-5`)、`status` の GPU ID を示す `CUDA_VISIBLE_DEVICES=g`、`CUDA_DEVICE_ORDER=PCI_BUS_ID`。
- NUMA ノードが複数あるホストでは、`qjob resources` がノードごとの表を表示します。また、割り当てられた CPU は、割り当てられた GPU と同じノードにあります(`lscpu -e=CPU,NODE`、`nvidia-smi topo -m` と見比べてください)。

### 7. メモリ上限を超えたジョブだけが強制終了される

テスト用アカウントのシェルで、まず隣で実行され続けるジョブを投入し、次にメモリ上限を超えるジョブを投入します(`tail /dev/zero` は、終わりのない 1 行をメモリに読み込みます)。

```bash
printf '#!/usr/bin/env bash\n#QJOB --name neighbour --mem 256M\nsleep 300\n' > neighbour.sh
printf '#!/usr/bin/env bash\n#QJOB --name hog --mem 256M\ntail /dev/zero\n' > hog.sh
$QJOB submit neighbour.sh
$QJOB submit hog.sh
sleep 15
$QJOB status
$QJOB status <hog id>
```

期待される結果(表の列は `ID`、`NAME`、`STATUS`、...): `hog` は `failed` です。その詳細には `Fail reason  : oom` と `Peak memory  : <n> MB` が表示され、n は 256 に近い値です。`neighbour` はまだ `running` です。`sudo journalctl -u qjob --since "2 min ago"` にエラーは出ていません。先に進む前に、`neighbour` をキャンセルしてください(`$QJOB cancel <neighbour id>`)。

### 8. デーモンの再起動と `daemon-reexec` をまたいで制限が保たれる

テスト用アカウントのシェルで、実行され続けるジョブを起動し、その cgroup を控えます。

```bash
printf '#!/usr/bin/env bash\n#QJOB --name stay --cpus 2 --mem 300M\nsleep 600\n' > stay.sh
$QJOB submit stay.sh
STAY=<id>
CG=/sys/fs/cgroup/system.slice/qjob-jobs.service/job-$STAY
cat $CG/memory.max $CG/cpuset.cpus | tee /tmp/before.txt
```

期待される結果: `memory.max` は `314572800`(300 MiB)で、`cpuset.cpus` には 2 つの CPU が挙がります(`status $STAY` と同じ CPU)。

続いて、自分のシェルで実行します。自分のシェルには `STAY` と `CG` がまだないので、控えたジョブ ID を `STAY` に代入し、上と同じように `CG` を設定してから再起動します。

```bash
STAY=<id>
CG=/sys/fs/cgroup/system.slice/qjob-jobs.service/job-$STAY
sudo systemctl restart qjob
sleep 10
cat $CG/memory.max $CG/cpuset.cpus | diff - /tmp/before.txt && echo same
sudo systemctl daemon-reexec
sleep 5
cat $CG/memory.max $CG/cpuset.cpus | diff - /tmp/before.txt && echo same
```

続いて、テスト用アカウントのシェルで次を実行します。

```bash
$QJOB status $STAY
```

期待される結果: `same` が 2 回表示されます。ジョブは同じプロセスのまま `running` です(`pgrep -u qjobsmoke -f 'sleep 600'` は前後で同じ PID を表示します)。`systemctl is-active qjob-jobs.service` は `active` のままです。`/tmp/before.txt` は、その所有者であるテスト用アカウントのシェルで削除してください。`stay` は次のステップで使うので、実行させたままにしておきます。

### 9. 保持プロセスが死んだ場合

`qjob-jobs.service` のプロセスが、このユニットを生かし続けています。このプロセスが死ぬと、systemd はユニットを停止し、その中のジョブを終了させます。デーモンはそれを検知して終了し、再起動されます。そしてユニットが作り直されます。この間も、待機中のジョブは待機中のままでなければなりません。また、なくなりかけているユニットでジョブを起動しようとしたデーモンによって、待機中のジョブが `failed` にされてはいけません。

まず、テスト用アカウントのシェルで、まだ起動できないジョブを 2 つキューに入れます。どちらもメモリの全量を要求しますが、そのうち 300 MB は `stay` が使っています。

```bash
MEM=$(curl -s -H "Authorization: Bearer $(cat ~/.config/qjob/token)" "$QJOB_API_URL/resources" | jq .total_mem_mb)
printf '#!/usr/bin/env bash\n#QJOB --name wait --mem %sM\nsleep 10\n' "$MEM" > wait.sh
$QJOB submit wait.sh
$QJOB submit wait.sh
$QJOB status
```

期待される結果: 2 つの `wait` ジョブはどちらも `queued` です。それぞれの ID を控え、同じシェルで変数に代入してください(`W1=<first id>`、`W2=<second id>`)。続いて、自分のシェルで保持プロセスを kill します。

```bash
sudo systemctl show -p MainPID qjob-jobs.service
sudo kill -9 $(systemctl show -p MainPID --value qjob-jobs.service)
sleep 20
systemctl is-active qjob.service qjob-jobs.service
systemctl show -p MainPID qjob-jobs.service
sudo journalctl -u qjob --since "1 min ago" --no-pager | tail -n 20
```

続いて、テスト用アカウントのシェルで次を実行します。

```bash
$QJOB status $STAY
$QJOB status
```

期待される結果: 遅くとも 20 秒後には、両方のユニットが再び `active` になっています。ジョブ用ユニットの `MainPID` は新しい番号です。ジャーナルには、デーモンがジョブ用 cgroup についてのエラー(`is gone` または `cannot take jobs`)で終了し、再起動された(`Restart=on-failure`、5 秒)ことが出ています。`stay` は `failed` で、`Fail reason` は `terminated` か `lost` です。qjobsmoke の `sleep 600` のプロセスは残っていません(`pgrep -u qjobsmoke -f 'sleep 600'` は何も表示しません)。どちらの `wait` ジョブも `failed` ではなく、ジャーナルにも、それらについての `cannot start the job` 行はありません。どちらも `queued`、`running`、`done` のいずれかです。2 つのジョブは、デーモンが復帰すると 1 つずつ順に起動し、1 分以内に両方とも終わります。テスト用アカウントのシェルで、次のコマンドで確かめます。

```bash
$QJOB status $W1
$QJOB status $W2
```

期待される結果: どちらも `Status       : done` です。新しいジョブも正常に動きます(`$QJOB submit assign.sh` は `done` で終わります)。

### 10. `qjob admin down` はジョブを止めず、`--kill-jobs` は止める

テスト用アカウントのシェルで、次を実行します。

```bash
printf '#!/usr/bin/env bash\n#QJOB --name long --mem 128M\nsleep 900\n' > long.sh
$QJOB submit long.sh
LONG=<id>
```

自分のシェルで、このステップを始めた時刻を記録してから(ステップ 13 のジャーナルの確認は、この時刻から始めます。`STEP10` はこのシェルにだけあります)、デーモンを止めます。

```bash
STEP10=$(date '+%Y-%m-%d %H:%M:%S')
sudo "$QJOB" admin down
systemctl is-active qjob.service qjob-jobs.service
pgrep -u qjobsmoke -f 'sleep 900'
sudo "$QJOB" admin up
sleep 10
```

続いて、テスト用アカウントのシェルで次を実行します。

```bash
$QJOB status $LONG
```

期待される結果: `down` は `qjob stopped; running jobs continue. Use ...` を表示します。デーモンは `inactive`、ジョブ用ユニットは `active` です。`sleep 900` のプロセスはまだあります。`up` のあとも、ジョブは `running` のままです(開始時刻は元のまま)。

自分のシェルで、次を実行します。

```bash
sudo "$QJOB" admin down --kill-jobs
systemctl is-active qjob.service qjob-jobs.service
pgrep -u qjobsmoke -f 'sleep 900'
sudo "$QJOB" admin up
sleep 15
```

続いて、テスト用アカウントのシェルで次を実行します。

```bash
$QJOB status $LONG
```

期待される結果: `down --kill-jobs` は `qjob stopped; all running jobs were terminated.` を表示します。両方のユニットが `inactive` です。`sleep 900` のプロセスは残っていません。`up` のあと、`long` は `failed` で、`Fail reason  : terminated` と表示されます。

### 11. `qjob dash` の終了後も端末が使える

テスト用アカウントのシェル(パイプの中ではなく実際の端末)で、終了のしかたごとに 1 回ずつ実行します。毎回、終了したあとに何文字か入力し、入力した文字がエコーされること、カーソルが見えること、画面が通常の画面に戻ってそれまでの出力が見えることを確かめます。

```bash
$QJOB dash --refresh 1        # q で終了する
$QJOB dash --refresh 1        # Ctrl-C で終了する
$QJOB dash --refresh 1        # 自分のシェルから sudo kill -TERM <pid> を送って終了させる
```

3 つ目では、もう一方の端末にある自分のシェルを使います。`pgrep -u qjobsmoke -f 'qjob dash'` で PID を調べ、`sudo kill -TERM <pid>` でシグナルを送ります(このプロセスは qjobsmoke のものです)。

期待される結果: ダッシュボードには、ヘッダ、`Resources`/`Statistics`、`Running`、`Queued`、`Recently Completed`、フッタが表示され、毎秒更新されます。3 つのどの場合も、端末は正常な状態でシェルのプロンプトに戻ります(`stty -a` に `echo` と `icanon` が出ます)。どれか 1 つでも、終了後に端末が壊れていれば失敗です。`reset` を実行し、そのことを報告してください。

### 12. 予約がほかのユーザーのジョブを待ち、そのあとメンバーのジョブを受け持つ

このステップには 2 人のユーザーが登場します。このテストの管理者である qjobsmoke が GPU でジョブを動かし、一般のユーザーである qjobsmoke2 が、`self` モードでその GPU を予約します。予約は、そのジョブを待ち、ジョブが終わると有効になり、qjobsmoke2 のジョブを予約の GPU と CPU だけで動かし、期限が来ると、そのジョブを止めずに自分で終わらなければなりません。GPU ID は 2 つあれば足ります(ステップ 5 の `--gpus 2`)。確かめるのは `CUDA_VISIBLE_DEVICES` とジョブの `cpuset` だけなので、実際の GPU でなくてもかまいません。

自分のシェルで、このステップを始めた時刻を記録してから(最後のジャーナルの確認は、この時刻から始めます。`STEP12` はこのシェルにだけあります)、qjobsmoke2 にトークンとディレクトリを用意します。

```bash
STEP12=$(date '+%Y-%m-%d %H:%M:%S')
sudo "$QJOB" --env-file /srv/qjob/smoke.env admin create-token qjobsmoke2
sudo install -d -m 0755 -o qjobsmoke2 -g "$(id -gn qjobsmoke2)" /srv/qjob/smoke/other
```

期待される結果: `Token for qjobsmoke2: ...` と、qjobsmoke2 の `~/.config/qjob/token` を保存先とする `Token saved to` の行が表示されます。

テスト用アカウントのシェルで、上限付きで利用者が予約できるようにし、GPU を 10 分間使うジョブを起動します。

```bash
$QJOB admin set-resources --reservation-mode self --reservation-max-gpus 1 --reservation-max-time 1h
printf '#!/usr/bin/env bash\n#QJOB --name hold --gpus 1 --cpus 2 --mem 256M --walltime 00:10:00\nsleep 600\n' > hold.sh
$QJOB submit hold.sh
HOLD=<id>
$QJOB status $HOLD
```

期待される結果: `set-resources` は `Resources updated.` と、`Reservations  self-service (at most 1 GPU, at most 1h)` 行を含む資源の表を表示します。`hold` は `running` です。その `GPUs` 行(`GPUs         : 1 (IDs g)`)の GPU ID と、CPU ID を控えます。

3 つ目の端末で qjobsmoke2 のシェルを開き、このステップの終わりまで開いたままにします。`G` に控えた GPU ID `g` を設定し、上限で拒否される要求を 3 つと、許される要求を 1 つ試します。

```bash
sudo -u qjobsmoke2 -H bash --login
export QJOB_API_URL=http://127.0.0.1:8100
export QJOB=/usr/local/bin/qjob
cd /srv/qjob/smoke/other
G=<g>
$QJOB reservation create --gpus 2 --for 10m
$QJOB reservation create --gpu-ids $G --for 2h
$QJOB reservation create --gpu-ids $G --forever
$QJOB reservation create --gpu-ids $G --for 3m
```

期待される結果: 最初の 3 つは終了ステータス 1 で終わり、それぞれ `error: Requested GPU count 2 exceeds the limit of 1 per reservation.`、`error: Requested duration 7200 s exceeds the limit of 3600 s per reservation.`、`error: Only administrators may make a reservation without end.` を表示します。4 つ目は `Created reservation qjobsmoke2` と予約の内容を表示します。内容は、`Status       : pending`、`GPUs         : g (1 in use, free: —)`、GPU `g` の分け前の CPU(NUMA ノードが 1 つのホストで `--cpus 8 --gpus 2` なら 4 つ)、`Until        : 3m after ready`、`Waiting for  :` 行、`Estimate     : ready by` 行です。`Waiting for  :` 行は、qjobsmoke のジョブ `$HOLD`(ID で示されます)と、その GPU `g`、その CPU のうち予約に入っているものを示し、`ends by` にジョブの起動の 10 分後を示します。`Estimate     : ready by` も同じ時刻です。

引き続き qjobsmoke2 のシェルで、予約にジョブを投入します。

```bash
cat > rsv.sh <<'EOF'
#!/usr/bin/env bash
#QJOB --name rsv --gpus 1 --cpus 1 --mem 256M --walltime 00:10:00
echo "CUDA_VISIBLE_DEVICES=$CUDA_VISIBLE_DEVICES"
echo "cpuset: $(cat /sys/fs/cgroup$(cut -d: -f3 /proc/self/cgroup)/cpuset.cpus.effective)"
sleep 400
EOF
$QJOB submit rsv.sh
RSV=<id>
sleep 5
$QJOB status $RSV
$QJOB reservation list
```

期待される結果: `submit` は、`Submitted job <id>` の下に `Reservation: qjobsmoke2 (pending, ready by <time> at the latest)` を表示します。もう一方の GPU は空いていますが、ジョブは `queued` のままです。`status` には `Reservation  : qjobsmoke2` と `Waiting      : reservation is pending` が表示されます。一覧には予約が `pending` で表示され、その下に `waiting for job <hold の ID> (qjobsmoke): GPU g, ...` と `ready by <time> at the latest` が表示されます。

テスト用アカウントのシェルで、GPU を使っているジョブを終わらせます。

```bash
$QJOB cancel $HOLD
sleep 10
$QJOB resources
```

期待される結果: `resources` は `SCOPE` の表を表示します。表には、`shared` 行(もう一方の GPU と、予約されていない CPU)と、`qjobsmoke2` 行(GPU `g` とその CPU。使用中は `GPU 1/1`)があります。

qjobsmoke2 のシェルで、次を実行します。

```bash
$QJOB reservation show
$QJOB status $RSV
$QJOB log $RSV
```

期待される結果: `show` は、`Status       : active` と、キャンセルの数秒後の `Activated` の時刻と、その 3 分後の `Until` を表示します。ジョブは `running` で、`GPUs         : 1 (IDs g)` と表示され、`CPUs` 行には予約の CPU のうちの 1 つが表示されます。ログには、`CUDA_VISIBLE_DEVICES=g` と、ちょうどその CPU を示す `cpuset:` 行が出ます。

引き続き qjobsmoke2 のシェルで、予約が終わるまで待ちます。

```bash
sleep 200
$QJOB reservation list
$QJOB status $RSV
$QJOB cancel $RSV
```

期待される結果: `No reservations.` と、続いて `Mode: self (at most 1 GPU, at most 1h per reservation)` が表示されます。ジョブは、キャンセルするまで `running` のままです(予約の終了は、そのジョブを止めません)。続いて、qjobsmoke2 のシェルで `exit` を実行して抜けます。`exit` は、必ずその端末でだけ実行してください。

自分のシェルで、このステップの開始以降のデーモンのジャーナルを読みます。

```bash
sudo journalctl -u qjob --since "$STEP12" --no-pager | grep reservation
sudo journalctl -u qjob --since "$STEP12" --no-pager | grep ERROR || echo "no ERROR line"
```

期待される結果: `qjobsmoke2` について `created the reservation`、`activated the reservation: ...`、`removed the reservation: its deadline has passed` が表示され、続いて `no ERROR line` が表示されます。

### 13. logind

自分のシェルで、次を実行します。

```bash
busctl get-property org.freedesktop.login1 /org/freedesktop/login1 org.freedesktop.login1.Manager RemoveIPC
cat /etc/systemd/logind.conf.d/50-qjob.conf
sudo journalctl -u qjob --since "$STEP10" --no-pager | grep -i RemoveIPC || echo "no RemoveIPC warning"
```

期待される結果: `b false` と表示されます。ファイルには `[Login]` と `RemoveIPC=no` があります。ステップ 10 以降のジャーナルに `RemoveIPC` の警告はありません。ステップ 10 の `admin up` で、デーモンは 2 回起動しています(実効値がまだ `yes` だと、デーモンは起動時に警告を出します)。

### 14. 投入者がログアウトしてもジョブが生き残る

このステップでは、「ログアウトすると一時ディレクトリのファイルが消え、ジョブが止まる」という現象を再現します。SSH によるログインが必要で、qjobsmoke のほかのセッションがあってはいけません。`loginctl list-sessions` と `who` で確かめ、qjobsmoke の端末、`tmux` と `screen` のセッションを閉じてください。`sudo -u qjobsmoke` で開いたシェルはログインセッションに数えられませんが、これも閉じてください。

手元のワークステーションから、qjobsmoke として SSH でログインし、ジョブを投入します。

```bash
ssh qjobsmoke@<host>
export QJOB_API_URL=http://127.0.0.1:8100
cd /srv/qjob/smoke
cat > shm.sh <<'EOF'
#!/usr/bin/env bash
#QJOB --name shm-check --mem 256M --walltime 00:10:00
echo "written by the job" > /dev/shm/qjob-smoke-$QJOB_JOB_ID
sleep 120
cat /dev/shm/qjob-smoke-$QJOB_JOB_ID
rm -f /dev/shm/qjob-smoke-$QJOB_JOB_ID
EOF
/usr/local/bin/qjob submit shm.sh
```

ジョブ ID を控えます。`/usr/local/bin/qjob status <id>` が `running` を示し、`ls /dev/shm/qjob-smoke-*` でファイルが見えるまで待ちます。そのあと、**qjobsmoke のすべてのセッションからログアウトします**(すべてのセッションで `exit` を実行し、自分のシェルで `loginctl list-sessions` を実行して、qjobsmoke のセッションが 1 つもないことを確かめます)。150 秒待ってから、qjobsmoke として SSH で再びログインします。何よりも先に `QJOB_API_URL` を設定し直してください。以前に export した変数は、新しいログインには 1 つも残っていません。この変数がないと、クライアントは既定のアドレス `http://127.0.0.1:8000`、つまり本番の qjob のポートに接続します。

```bash
export QJOB_API_URL=http://127.0.0.1:8100
/usr/local/bin/qjob status <id>
/usr/local/bin/qjob log <id>
```

期待される結果: `Status       : done`、`Exit code    : 0` で、ログは `written by the job` です。ジョブが `cat: ... No such file or directory` で失敗した場合は、最後のセッションが終わったときに logind がファイルを削除しています。ステップ 13 と `loginctl show-session` を確かめてください。

### 15. 後片付け

テスト用アカウントのシェルがまだ開いている場合だけ(ステップ 14 で閉じるよう求めています)、そのシェルで `exit` を実行して抜けます。`exit` は必ずそのシェルで実行し、自分のシェルでは決して実行しないでください。自分のシェルには `$QJOB` が設定されています。続いて、自分のシェルで、`QJOB` がテスト対象の実行ファイルを指していることを確認します。

```bash
if [ -x "${QJOB:-}" ] && "$QJOB" --version | grep -q '^qjob 2\.'; then
  echo "QJOB=$QJOB"
else
  echo "STOP: QJOB does not name the Rust qjob; run: export QJOB=/usr/local/bin/qjob, then this check again" >&2
fi
```

`STOP` と表示された場合は、確認が `QJOB=...` と表示するまで、これ以降のコマンドを実行しないでください。そのまま進むと `sudo "$QJOB"` は何も実行せず、ユニットはテスト用データベースを開いたまま動き続け、ファイルだけが削除されます。

次のブロックは、ユニットが削除されたあとでだけ、テスト用ディレクトリと実行ファイルを削除します。実行ファイルを削除するのは、`PATH` で `/usr/local/bin` が先にあるユーザーが、本番の Python 版に対して 2.x の client を実行してしまうのを防ぐためです。

```bash
sudo "$QJOB" admin uninstall --yes
systemctl list-units 'qjob*' --all --no-pager
ls /etc/systemd/system | grep -i qjob || echo "no qjob units"
ls /etc/systemd/logind.conf.d 2>/dev/null | grep qjob || echo "no qjob logind drop-in"
if sudo -u postgres psql -tAc "SELECT shobj_description(oid, 'pg_database') FROM pg_database WHERE datname = 'qjob_smoke'" | grep -qx qjob-smoke-test; then
  sudo -u postgres psql -c "DROP DATABASE qjob_smoke"
else
  echo "the database qjob_smoke was not created by step 4 of this procedure: not dropped" >&2
fi
if sudo -u postgres psql -tAc "SELECT shobj_description(oid, 'pg_authid') FROM pg_roles WHERE rolname = 'qjob_smoke'" | grep -qx qjob-smoke-test; then
  sudo -u postgres psql -c "DROP ROLE qjob_smoke"
else
  echo "the role qjob_smoke was not created by step 4 of this procedure: not dropped" >&2
fi
if [ -e /etc/systemd/system/qjob.service ] || [ -e /etc/systemd/system/qjob-jobs.service ]; then
  echo "the qjob units are still installed: /srv/qjob/smoke and $QJOB kept; run uninstall again" >&2
else
  sudo rm -rf /srv/qjob/smoke /srv/qjob/smoke.env
  sudo rm "$QJOB" && echo "removed $QJOB"
fi
```

期待される結果: `uninstall` は両方のユニットを停止し、削除したファイルごとに `Removed ...` を(存在しないファイルには `Not found, skipping` を)表示し、`Services uninstalled.` を表示します。`qjob*` という名前のユニットは残っていません。logind のドロップインも残っていません。`DROP DATABASE` と `DROP ROLE` が表示されます(テスト用のデータベースとロールは削除されています)。`removed /usr/local/bin/qjob` が表示され、そのあと `command -v qjob` は `/usr/local/bin/qjob` を表示しません。`RemoveIPC` の設定は元の値に戻ります。

最後に、テスト用アカウントを削除します。アカウントのプロセスが動いている間は `userdel` が失敗するので、先に自分のシェルで確かめます。

```bash
pgrep -u qjobsmoke,qjobsmoke2 -l || echo "no process of qjobsmoke or qjobsmoke2"
```

期待される結果: `no process of qjobsmoke or qjobsmoke2` と表示されます。プロセスが表示された場合(シェル、SSH セッション、最後のログアウトのあとも数秒残るアカウントの `systemd --user`)は、それらを閉じるか、`sudo pkill -KILL -u qjobsmoke,qjobsmoke2` で終了させてから、もう一度確かめます。そのうえで、自分のシェルで次を実行します。

```bash
for account in qjobsmoke qjobsmoke2; do
  if getent passwd "$account" | grep -q ':qjob-smoke-test-account:'; then
    sudo userdel -r "$account"
  else
    echo "$account was not created by step 4 of this procedure: not removed" >&2
  fi
done
id qjobsmoke; id qjobsmoke2
```

期待される結果: `id: 'qjobsmoke': no such user` と `id: 'qjobsmoke2': no such user` が表示されます(終了ステータス 1)。アカウントとそのホームディレクトリは削除されています。

---

## Python 版への切り戻し

パート B は Python 版のユニットを置き換えます。テストが失敗し、本番を元に戻す必要がある場合は、次のようにします。

1. `sudo "$QJOB" admin uninstall --yes` を実行します(ステップ 15)。
2. **Python 版**の実行ファイルで、そのユニットを入れ直します。ユニットにその実行ファイルのパスが書き込まれるよう、フルパスで指定します。Python 版の README のとおり、`sudo /path/to/python/qjob admin install --svc-env-file /absolute/path/to/.env` と `sudo /path/to/python/qjob admin up` を実行します。Python 版のテーブルは一度も変更されていない(Rust 版は `qjob` スキーマの中で動く)ので、データを復元する必要はありません。また、テストではアカウント `qjobsmoke` と `qjobsmoke2`(`userdel -r` で削除される)だけを使ったので、実在の利用者のトークンファイル `~/.config/qjob/token` は上書きされていません(代わりに実在のアカウントを使った場合は、バックアップしておいたそのアカウントのトークンファイルを戻すか、Python 版の `api_tokens` テーブルにあるそのアカウントの行を削除し、Python 版の `create-token` で新しいトークンを発行してください)。Python 版のサービスを停止した時点で実行中だったジョブは失われています。

## 結果の記録

ステップごとに、日付、ホスト、「期待される結果」と異なった出力、バージョン(`qjob --version`)を記録してください。失敗したステップは、報告すべき不具合です。`sudo journalctl -u qjob -u qjob-jobs --since "<start of step>"` の出力を添えて報告してください。
