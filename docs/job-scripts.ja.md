# ジョブスクリプト

[ドキュメントの目次](index.ja.md) · English: [job-scripts.md](job-scripts.md)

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

## ディレクティブ一覧

| ディレクティブ | 意味 | 既定値 |
| --- | --- | --- |
| `--name <NAME>` | 人が読むためのジョブ名。省くと、読みやすい名前がランダムに生成されます。制御文字(端末のエスケープシーケンスなど)を含む名前は拒否されます。 | 自動生成 |
| `--cpus <N>` | 要求する CPU コア数。0 より大きくなければなりません。 | `1` |
| `--gpus <N>` | 要求する GPU デバイス数。0 以上でなければなりません。GPU を 2 枚以上要求すると、連続する GPU ID に配置されます([GPU の配置](scheduling.ja.md#gpu-の配置)を参照)。 | `0` |
| `--mem <SIZE>` | メモリの要求量。これがそのままジョブのメモリ上限になります([メモリ上限](job-lifecycle.ja.md#メモリ上限)を参照)。`512M`、`8G`、`1T` などの値を指定できます。単位のない値はバイトと解釈されます。 | `1G` |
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

それ以外の点では、ジョブの環境は、デーモンの環境にデーモンの env ファイル(`--env-file`)の項目を加えたものから始まります(実際の環境にある変数がファイルより優先されます)。そのため、ユニットファイルや env ファイルで設定した変数はジョブに届きます。ただし、デーモン自身、デーモンを起動したセッション、デーモンのデータベース接続を表す変数は除かれます。

- systemd のサービスの状態: `INVOCATION_ID`、`JOURNAL_STREAM`、`NOTIFY_SOCKET`、`LISTEN_*`、`WATCHDOG_*`、`*_DIRECTORY`。
- デーモンを起動した人のセッション: すべての `XDG_*` と `SSH_*` の変数、`DBUS_SESSION_BUS_ADDRESS`、`SUDO_*`、`MAIL`、`PWD`、`OLDPWD`、`DISPLAY`、`WAYLAND_DISPLAY`、`XAUTHORITY`、`TMUX`、`TMUX_PANE`、`STY`、`KRB5CCNAME`、および一時ディレクトリの変数 `TMPDIR`、`TMP`、`TEMP`、`TEMPDIR`。一時ディレクトリの変数は、ログアウトで消える場所を指していることがあります。
- デーモン自身のインタープリタの設定: `VIRTUAL_ENV`、`PYTHONPATH`、`PYTHONHOME`、`CONDA_*`、`LD_PRELOAD`。これらを残すと、すべてのジョブの中で `python` が乗っ取られます。
- デーモンのすべての `QJOB_*` 変数(データベース URL、管理者のリスト、トークンのパス、TLS の設定など)。ジョブ自身の `QJOB_JOB_ID`、`QJOB_JOB_NAME`、`QJOB_USER` は、そのあとで追加されます。
- データベース接続の既定値: `DATABASE_URL` と、libpq と sqlx が接続設定として読む `PG*` 変数(`PGHOST`、`PGPORT`、`PGUSER`、`PGPASSWORD`、`PGPASSFILE`、`PGSERVICE`、`PGSSL*` の各変数など)。`PGTZ` など、それ以外の `PG*` 変数は渡されます。
