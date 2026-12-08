# qjob

English: [README.md](README.md)

> [!NOTE]
> `main` ブランチは、Rust で書かれた qjob 2.x になりました。従来の Python 実装(qjob 1.x)は [`release/python`](https://github.com/ShineiArakawa/qjob/tree/release/python) ブランチに移りました。Python 版のサーバーをこの版へ移す手順は、[Python 版からの移行](docs/migrating-from-python.ja.md)を参照してください。

qjob は、複数人で共有する 1 台の GPU サーバーのための、軽量なジョブスケジューラです。利用者は普通のシェルスクリプトを書き、必要な資源(CPU、GPU、メモリ、時間)を `#QJOB` で始まるコメント行に書いて投入します。qjob はジョブをキューに入れ、要求された資源が空いたときに起動します。そのため、利用者どうしで同じ GPU を取り合うことがなくなります。

想定しているのは、研究室の共有サーバーです。Slurm のような本格的な HPC スケジューラを入れるほどではない、という環境に向いています。

## 1. 特徴

- **ジョブは普通のシェルスクリプトです。** 資源の要求は、スクリプトの先頭に `#QJOB` のコメント行として書きます。ほかに覚えることはありません。
- **ジョブごとに資源を割り当てます。** ジョブには、`CUDA_VISIBLE_DEVICES` で専用の GPU が渡され、CPU コアが固定され、メモリ上限がかかります。メモリ上限を超えたジョブは、ほかのジョブに影響を与えずに停止されます。
- **公平に順番を決めます。** ジョブには優先度があり、待っているジョブの優先度は時間とともに上がります。短いジョブは、キューの先頭のジョブを遅らせない範囲で、空いた隙間に入ります。
- **ハードウェアの構成に合わせて配置します。** 複数の GPU を使うジョブには連続した GPU ID を割り当て、CPU はその GPU と同じ NUMA ノードから選びます。
- **資源を予約できます。** GPU、CPU、メモリを、期限を決めて特定のユーザーのために確保できます。
- **保守作業をしてもジョブは止まりません。** ジョブは投入したユーザーの権限で動き、qjob のデーモンを再起動または更新している間も動き続けます。
- **実行ファイルは 1 つです。** `qjob` が、コマンドラインクライアント、デーモン、ターミナル用のダッシュボードを兼ねます。デーモンは REST API も提供します。

## 2. 必要なもの

- systemd と cgroup v2 を使う Linux 5.4 以降。コントローラを cgroup v1 が持っているホストでは、メモリ上限なしで動きます([cgroup v1 を使うホスト](docs/installation.ja.md#cgroup-v1-を使うホスト)を参照)
- PostgreSQL
- Rust ツールチェーン(qjob のビルドに使います。[rustup](https://rustup.rs) を使えば、適切な版が自動で入ります)
- root 権限(サービスのインストールに使います)

## 3. インストール

以下の手順は、管理者がサーバーごとに 1 回だけ行います。各手順の詳細とオプションは、[インストールと初期設定](docs/installation.ja.md)を参照してください。

### 3.1 実行ファイルのビルド

```bash
git clone https://github.com/ShineiArakawa/qjob.git
cd qjob
cargo install --locked --path crates/qjob-cli
sudo install -m 0755 ~/.cargo/bin/qjob /usr/local/bin/qjob
```

### 3.2 データベースと設定ファイルの作成

qjob 用の PostgreSQL ユーザーとデータベースを作ります。

```bash
sudo -u postgres psql -c "CREATE USER qjob WITH PASSWORD 'your_password'"
sudo -u postgres psql -c "CREATE DATABASE qjob OWNER qjob"
```

データベースの URL と管理者のユーザー名を、root だけが読めるファイル `/srv/qjob/.env` に書きます。`your_password` と `alice` は置き換えてください。

```bash
sudo mkdir -p /srv/qjob
sudo sh -c 'umask 077; cat >> /srv/qjob/.env' <<'EOF'
QJOB_DB_URL=postgresql://qjob:your_password@localhost:5432/qjob
QJOB_ADMIN_USERS=alice
EOF
```

### 3.3 サービスの起動

```bash
sudo qjob --env-file /srv/qjob/.env admin migrate    # テーブルを作る
sudo qjob admin install --env-file /srv/qjob/.env    # systemd ユニットを書き込む
sudo qjob admin up                                   # デーモンを起動する
```

### 3.4 ユーザーと資源の登録

利用者には、1 人ずつトークンが必要です。管理者と各利用者のトークンを作ります。トークンは、そのユーザーの `~/.config/qjob/token` に保存されます。

```bash
sudo qjob --env-file /srv/qjob/.env admin create-token alice
```

次に、管理者のユーザーで、qjob が管理する資源を設定し、結果を確認します。

```bash
qjob admin set-resources --cpus 32 --gpus 4 --mem 256G --max-walltime 24:00:00
qjob resources
```

## 4. 使い方

### 4.1 ジョブスクリプトを書く

ジョブスクリプトは、ジョブに必要な資源を先頭の行に書いたシェルスクリプトです。

```bash
#!/usr/bin/env bash
#QJOB --name train-vit
#QJOB --cpus 8 --gpus 1
#QJOB --mem 32G --walltime 08:00:00

set -euo pipefail
python train.py
```

| ディレクティブ | 意味 | 既定値 |
| --- | --- | --- |
| `--name <NAME>` | ジョブの名前 | 自動生成 |
| `--cpus <N>` | CPU コアの数 | `1` |
| `--gpus <N>` | GPU の数 | `0` |
| `--mem <SIZE>` | メモリ上限(`512M`、`32G` など) | `1G` |
| `--walltime <HH:MM:SS>` | 実行時間の上限。超えるとジョブは停止されます | サーバーの上限。上限がなければ無制限 |
| `--priority <LEVEL>` | キューでの優先度。`low`、`normal`、`high`、または `0` から `100` の数値 | `normal` |

`#QJOB` の行は、最初の空行より前に書いてください。詳しくは[ジョブスクリプト](docs/job-scripts.ja.md)を参照してください。スクリプトの例は [`examples/`](examples) にあります。

### 4.2 ジョブを投入して経過を見る

```bash
qjob submit train.sh       # ジョブをキューに入れる(ジョブ ID が表示される)
qjob status                # 自分のジョブの一覧
qjob status <job_id>       # 1 つのジョブの詳細
qjob log <job_id>          # ジョブの出力(標準エラー出力は --stderr)
qjob cancel <job_id>       # ジョブをキャンセルする
```

ジョブは、投入したユーザーの権限で、投入したときのディレクトリで動きます。出力は、スクリプトと同じ場所の `train.sh.<job_id>.stdout.log` と `train.sh.<job_id>.stderr.log` に書かれます。

### 4.3 サーバーの状況を見る

```bash
qjob resources             # CPU、GPU、メモリの総量、使用量、空き
qjob status --all-users    # 全ユーザーのジョブ
qjob dash                  # ダッシュボード(q で終了)
```

### 4.4 資源を予約する

予約は、期限を決めて GPU を特定のユーザーのために確保する機能です。次の例では、自分と bob のために GPU 2 台を 3 日間予約します。

```bash
qjob reservation create --gpus 2 --for 3d --member bob
qjob reservation list
```

既定では、予約を作成できるのは管理者だけです。詳しくは[資源の予約](docs/reservations.ja.md)を参照してください。

## 5. ドキュメント

詳しい説明は [`docs/`](docs/index.ja.md) にあります。

| ページ | 内容 |
| --- | --- |
| [インストールと初期設定](docs/installation.ja.md) | インストールの各手順の詳細と、qjob の更新方法 |
| [ジョブスクリプト](docs/job-scripts.ja.md) | すべてのディレクティブと、ジョブの実行環境 |
| [コマンドライン](docs/cli.ja.md) | 利用者向けのすべてのコマンドとオプション |
| [ジョブの状態とメモリ上限](docs/job-lifecycle.ja.md) | 各状態の意味と、ジョブが失敗した理由の調べ方 |
| [資源の予約](docs/reservations.ja.md) | 予約の作成と管理 |
| [スケジューリング](docs/scheduling.ja.md) | どのジョブを、どの GPU と CPU で起動するかの決め方 |
| [管理](docs/administration.ja.md) | 管理コマンド、トークン、再起動、TLS |
| [設定](docs/configuration.ja.md) | 環境変数と env ファイル |
| [REST API](docs/api.ja.md) | コマンドラインが使っているエンドポイント |
| [運用上の注意と制限](docs/limitations.ja.md) | qjob が行わないこと |
| [Python 版からの移行](docs/migrating-from-python.ja.md) | qjob 1.x のサーバーを移行する手順 |

このリポジトリには、[`skills/qjob/`](skills/qjob) も入っています。長時間の処理や GPU を使う処理を qjob 経由で実行するよう [Claude Code](https://claude.com/claude-code) に教えるスキルです。使うには、このディレクトリを `~/.claude/skills/qjob` にコピーします。
