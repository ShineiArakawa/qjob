# qjob Rust 実装 設計書

- 日付: 2026-12-05
- ブランチ: `rust_impl`(ワークツリー `/home/araka/tools/qjob_rust`)
- 参照元: Python 実装 v1.4.0(`main` ブランチ、`/home/araka/tools/qjob`)

凡例: **【決定】** はユーザーが選んだもの、**【提案】** は設計者の判断でありユーザーが覆せるもの。

## 1. 目的

qjob のサーバー側とクライアント側をすべて Rust で実装し直す。狙いは次の 4 点。

1. 処理の高速化
2. メモリ消費量の削減
3. メモリ安全性の確保
4. 次世代規格への対応

「次世代規格」は次の 3 群を指す【決定】。HTTP/3 は対象外。

- HTTP/2 と TLS 1.3
- OpenAPI 3.1 と RFC 9457(Problem Details)
- Linux 側の新機構: cgroup v2、pidfd、systemd の sd_notify

現行の常駐コストは、2 サービス・計 7 プロセスで RSS の単純合計が約 590 MB である(このホストでの実測)。

## 2. ゴール・非ゴール・アンチゴール

### ゴール

- Python 実装と同じ機能を Rust で提供する。ユーザー向けコマンド(`submit` / `status` / `cancel` / `log` / `resources` / `dash`)は名前・オプション・意味を変えない。
- 稼働中の PostgreSQL データベースをそのまま引き継ぐ(ジョブ履歴、トークン、資源設定)。
- スケジューリング結果が Python 実装と一致する(優先度 aging、EASY バックフィル、連続 GPU ブロックの best fit)。
- §1 の次世代規格に対応する。
- 目標値【提案】: デーモンのアイドル時 RSS 50 MB 以下、`qjob status` の所要時間 20 ms 以下(ローカル API 相手)。完成時に実測して報告する。

### 非ゴール

- 複数ノード対応、HTTP/3。
- デーモン再起動をまたいだジョブの生存。現行と同じく、停止時は実行中ジョブを終了させ、異常終了後の再起動では `failed` にする。
- GPU メモリの制限、cgroup によるデバイスアクセス制御。GPU の割り当ては現行どおり `CUDA_VISIBLE_DEVICES` による。
- スクリプト本体のアップロード、トークン失効コマンド、systemd watchdog。
- Linux 以外の OS。

### アンチゴール

- 開発・テストが本番の DB やサービスに触れること。このホストでは Python 版が本番稼働しており、開発シェルの `QJOB_DB_URL` は本番を指している。
- `rust_impl` ブランチに Python 実装が入ること。
- `unsafe` が指定の 1 箇所以外に広がること。
- Python 版の長い docstring を引き写すこと。

## 3. 制約

- Rust 2024 edition、安定版ツールチェーン(手元は rustc 1.100.1)。
- 対象 OS は Linux。本番ホストは cgroup v2、systemd 259、PostgreSQL 18。
- デーモンは root で動かす前提。非 root でも起動でき、その場合は権限降格を省く(現行と同じ)。cgroup を使うかどうかは root かどうかではなく、委譲された cgroup に書き込めるかで決める(§7.5)。
- 設計者の環境では sudo が使えない。root が必要な経路(権限降格、systemd ユニット配下の cgroup、`admin install`)は自動テストできないので、手順書つきのスモークテストを用意し、ユーザーに実行を依頼する。

## 4. 採用ライブラリ

バージョンは 2026-12-05 時点の crates.io 最新安定版。

| 領域 | 採用 | 区分 |
| --- | --- | --- |
| 非同期ランタイム | tokio 1.54 | 提案 |
| Web フレームワーク | axum 0.8 + tower-http | 決定 |
| TLS | rustls 0.23(aws-lc-rs、TLS 1.3 のみ許可)、axum-server 0.9 | 決定 / 組み合わせは提案 |
| OpenAPI 3.1 | utoipa 6 + utoipa-axum、文書 UI は utoipa-scalar | 決定 / UI は提案 |
| RFC 9457 | problem_details 0.11 | 決定 |
| DB | sqlx 0.9(PostgreSQL、マクロによるコンパイル時検証、内蔵マイグレーション) | 決定 |
| 日時 | jiff 1.1 + jiff-sqlx 1.0 | 決定 |
| OS 連携 | nix 0.32 | 決定 |
| cgroup v2 | 追加依存なし(`std::fs` で直接操作) | 決定 |
| systemd 通知 | sd-notify 0.5 | 提案 |
| HTTP クライアント | reqwest 0.13(rustls、HTTP/2) | 提案 |
| CLI | clap 4.6(derive、env)+ clap_complete | 提案 |
| `#QJOB` の字句解析 | shlex 2 | 提案 |
| シリアライズ | serde / serde_json | 提案 |
| ダッシュボード | ratatui 0.30 + crossterm 0.29 | 提案 |
| 表出力 | comfy-table 8 | 提案 |
| ログ | tracing + tracing-subscriber + tracing-journald | 提案 |
| エラー処理 | thiserror(ライブラリ層)+ anyhow(バイナリ最上位) | 決定 |
| `.env` | dotenvy | 提案 |
| トークン | getrandom + sha2 | 提案 |
| ジョブ名生成 | petname | 提案 |
| テスト | `#[sqlx::test]`、rstest、insta、proptest | 決定 |

補足:

- 入力検証は検証用クレートを使わず、newtype と `TryFrom` で行う【提案】。
- utoipa 6 の jiff 連携は jiff 0.2 向けなので、jiff 1.x の型にはスキーマ注釈を手で付ける。
- problem_details 0.11 の utoipa 連携は utoipa 5 向けなので、Problem Details の OpenAPI スキーマも手で書く。
- アロケータはシステム標準のままにする【提案】。

## 5. 検討した方式

プロセス構成について 3 案を比べた。

| 案 | 内容 | 長所 | 短所 |
| --- | --- | --- | --- |
| A. 単一デーモン | API とスケジューラを 1 プロセスに統合し、プロセス内通知で連携する | ポーリングが不要で即時に反応する。プロセスと DB 接続が 1 系統になる。cgroup の委譲が 1 ユニットで済む | `admin serve` / `admin scheduler` が 1 コマンドになる。API だけの再起動ができない |
| B. 2 プロセス・忠実移植 | 現行どおり別プロセスにし、DB ポーリングで連携する | 運用手順が変わらない | 最大 2 秒の遅延と DB 負荷が残る |
| C. 2 プロセス + LISTEN/NOTIFY | 構成は B のまま、PostgreSQL の通知で起こす | 運用を変えずに即時性を得る | 通知用の常時接続と再接続処理が増える |

**A を採用する【決定】。** 高速化とメモリ削減という目的に最も合い、cgroup の委譲も単純になる。

## 6. 全体構成

### 6.1 ワークスペース【提案】

リポジトリ直下を Cargo ワークスペースにし、`crates/` 以下に分ける。

| クレート | 役割 | I/O |
| --- | --- | --- |
| `qjob-core` | ドメインの純粋ロジック。ディレクティブ解析、単位(メモリ・walltime・優先度)、GPU ブロック、スケジューリング計画 | なし |
| `qjob-api` | REST の送受信型(serde + utoipa)。サーバーとクライアントで共有 | なし |
| `qjob-db` | sqlx のプール、マイグレーション、クエリ | DB |
| `qjob-spawn` | 子プロセスの起動(`pre_exec` の登録)。`unsafe` を含む唯一のクレート | プロセス |
| `qjob-daemon` | axum の API、スケジューラ、ランナー、cgroup、sd_notify | DB・プロセス |
| `qjob-client` | reqwest による API クライアント | HTTP |
| `qjob`(`crates/qjob-cli`) | 実行ファイル `qjob`。clap のコマンド、表出力、ダッシュボード、systemd ユニットの生成 | すべて |

実行ファイルは現行と同じく `qjob` 1 つにする。デーモンも `qjob admin daemon` で起動する。

### 6.2 `unsafe` の扱い【決定】

- `qjob-spawn` 以外のすべてのクレートで `unsafe_code = "forbid"` とする。
- `forbid` は内側から緩められないので、`unsafe` は専用の小さなクレート `qjob-spawn` に隔離する。このクレートだけ `deny` とし、`pre_exec` を登録する 1 ブロックにだけ許可を付ける。
- `pre_exec` のクロージャは fork 後に走るので、システムコールだけを呼ぶ。メモリ確保やロック取得をしない。必要な値(uid、gid、補助グループ、CPU 集合、ファイル記述子、パスの `CString`)はすべて fork 前に用意する。

### 6.3 コード規約【決定】

- コメントは rustdoc の規約に従う(`///` と `//!`、1 行目は要約、必要なときだけ `# Errors` / `# Panics` / `# Safety`)。
- 長く書かない。エッセンスだけを簡潔に書く。自明なコードにはコメントを付けない。
- lint は clippy の `all` と `pedantic` を警告にし、公開項目には `missing_docs` を警告にする【提案】。

## 7. デーモン

`qjob admin daemon` が 1 プロセスで次を動かす。

```
            ┌────────────── qjob admin daemon ──────────────┐
 CLI ─HTTP─▶│ API (axum) ──通知──▶ スケジューラ ──起動──▶ ランナー │──▶ ジョブ (bash)
            │     │                    │                   │      │
            └─────┼────────────────────┼───────────────────┼──────┘
                  ▼                    ▼                   ▼
                          PostgreSQL(状態の正本)
```

### 7.1 起動と停止

起動時の順序:

1. `.env` と環境変数を読む。
2. DB に接続し、スキーマが最新かを確かめる。古い、または未知の版なら、`qjob admin migrate` を案内して終了する。デーモンはマイグレーションを適用しない(§8)。
3. アドバイザリロック `pg_try_advisory_lock(0x716A6F62)` を専用接続で取る。取れなければ終了する。Python 版と同じキーなので、Python 版スケジューラとの同時稼働も防げる。
4. cgroup の利用可否を判定する(§7.5)。
5. `running` / `cancelling` のまま残ったジョブを `failed` にする(現行の孤児回復)。残った cgroup があれば中のプロセスを終了させて削除する。
6. リッスンを開始し、`READY=1` を通知する。

停止時(SIGTERM / SIGINT)の順序:

1. `STOPPING=1` を通知し、新規接続の受け付けをやめる。
2. スケジューラを止める。
3. 実行中の全ジョブに SIGTERM を送り、10 秒待って残りを SIGKILL する。
4. それらのジョブを `failed` として記録し、ロックを解放して終了する。

### 7.2 API

- エンドポイントと JSON の形は現行と同じ(§9)。
- 認証は Bearer トークン。トークンの SHA-256 hex を `api_tokens` から引く。形式は現行と同じなので、既存トークンはそのまま使える。
- 管理者の判定は現行と同じ。`QJOB_ADMIN_USERS`(既定 `root`)に含まれるか、OS グループ `qjob_admin` に属すること。
- 認可の規則は現行と同一にし、Python 版のテストケースを移して固定する。

### 7.3 スケジューラ

イベント駆動にする。次のいずれかで起きて 1 回分の計画を立てる。

- ジョブの投入、キャンセル、終了
- 資源設定の更新
- 定期再評価。`--poll-interval` で指定し、既定は 30 秒【提案】。aging による順位の変動と、DB の外部変更を拾うために残す。現行の既定は 2 秒だが、イベントで即時に起きるので延ばす。

計画は `qjob-core` の純粋関数にする【提案】。入力は現在時刻、資源設定、実行中ジョブ、待機ジョブ、空きスロット数。出力は起動するジョブと割り当て(CPU ID、GPU ID)の列、および満たせないジョブの集合。

アルゴリズムは Python 版 `qjob/core/scheduler.py` の `_tick` と同じ結果を出す。

- 実効優先度は `min(100, 優先度 + 5 × 待ち時間[h])`。実効優先度の降順、投入時刻の昇順に並べる。
- 現在の設定では決して満たせないジョブは飛ばす。警告ログは `Skipping job <id>` で始め、同じジョブについては状態が変わるまで 1 回だけ出す。
- 先頭から順に起動する。先頭が入らなければ予約ウィンドウを見積もり、walltime が「ウィンドウ × 0.9」以下の後続ジョブだけをバックフィルして、その回を終える。
- GPU は連続 ID のブロックに置く。長さが足りる空き区間のうち最短のもの、同じ長さなら開始 ID の小さいものを選ぶ。
- CPU は空いている ID の小さい順に取る。
- 同時実行数は `--max-workers`(既定 64)で抑える。

現行との違いは使用量の持ち方だけである。`resources` 行の使用量カウンタをやめ、`running` / `cancelling` のジョブの割り当てから毎回導出する【提案】。カウンタと GPU ID の表示が食い違う現行の注意点がなくなる。

1 回の処理は 1 トランザクションで行い、`resources` 行を `FOR UPDATE` でロックする。ジョブを `running` にして割り当てを書き込み、コミット後にランナーへ渡す。

### 7.4 ランナー

ジョブ 1 件につき 1 つの tokio タスクを持つ。挙動は Python 版 `qjob/core/runner.py` と同じにする。

- コマンドは `bash <script_path>`。作業ディレクトリは投入時の `workdir`、なければスクリプトの親ディレクトリ。
- 環境変数は現行と同じ規則で作る。デーモン固有の変数を除き、`HOME` / `USER` / `LOGNAME` / `SHELL` / `PATH`、`CUDA_VISIBLE_DEVICES`、`CUDA_DEVICE_ORDER`、`QJOB_JOB_ID` / `QJOB_JOB_NAME` / `QJOB_USER` を設定する。除外リストには新設のデーモン設定変数も加える。
- `PATH` の決め方も現行と同じ(`QJOB_JOB_PATH`、ログインシェルの問い合わせ、`/etc/login.defs`、既定値の順。ユーザーごとにキャッシュ)。
- ログは現行と同じ場所に書く。スクリプトと同じディレクトリの `<script>.<job_id>.stdout.log` と `<script>.<job_id>.stderr.log`。
- walltime を超えたら SIGTERM を送り、10 秒後に SIGKILL する。
- 終了コードは現行と同じ表現にする。シグナルで終わった場合は負のシグナル番号。
- 終了時の状態は、終了コード 0 で `done`、それ以外で `failed`、キャンセル要求中なら `cancelled`。

子プロセスでは exec の前に、次の順で処理する(§6.2 の `pre_exec`)。

1. ジョブの cgroup に入る(cgroup が使えるとき)。
2. 新しいセッションを作る(`setsid`)。
3. 割り当てられた CPU に固定する(`sched_setaffinity`)。`taskset` コマンドへの依存はなくなる【決定】。
4. root のときは権限を落とす。`setgroups`(補助グループ)、`setgid`、`setuid` の順。
5. ログファイルを開き、標準出力と標準エラーにつなぐ。

キャンセルはプロセス内で伝える。API がジョブを `cancelling` にしてランナーに通知し、ランナーが SIGTERM を送って 10 秒後に SIGKILL する。現行の「ジョブごとに 2 秒おきの DB ポーリング」はなくなる。スケジューラが `running` にした直後で起動前のジョブにも通知が届くようにする。

現行からの変更点【提案】:

- **ログファイルを権限降格のあとに開く。** 現行は root がユーザー指定の場所にファイルを作って所有者を変えるので、シンボリックリンクを置かれると任意のファイルを壊せる。ジョブのユーザーとして開けば起きない。副作用として、ユーザーが書き込めないディレクトリにあるスクリプトは起動に失敗する。
- **ログの読み出しを検査する。** `GET /jobs/{id}/log` では、シンボリックリンクをたどらずに開き、通常ファイルで所有者がジョブのユーザーであることを確かめる。root のデーモン経由で他人のファイルを読まれるのを防ぐ。
- **失敗理由を記録する。** `jobs.fail_reason` を追加し、`walltime` / `oom` / `spawn` / `orphaned` / `shutdown` のいずれかを入れる。通常の非 0 終了では空のまま。`qjob status <id>` と API の応答に出す。

### 7.5 cgroup v2【決定: 直接操作、メモリ制限は管理者が切り替え】

systemd ユニットに `Delegate=yes` を付け、委譲された cgroup の下にジョブごとの cgroup を作る。

- デーモン自身は委譲された cgroup の直下ではなく、その下のサブグループに入る(`DelegateSubgroup=`、または起動時に自分で移動)。
- ジョブごとに `job-<id>` を作り、`cpuset.cpus` に割り当て CPU を書く。
- メモリ制限が有効なら `memory.max` に要求量を書き、`memory.swap.max` を 0 にする。
- 強制終了は `cgroup.kill` で行う。プロセスグループを抜けた子孫も確実に止まる。
- ジョブの本体が終わったら、cgroup に残ったプロセスも終了させてから cgroup を消す【提案】。現行は残ったプロセスが GPU を握り続けても検知できない。
- 終了後に `memory.events` を読み、OOM で落ちていれば `fail_reason = oom` とする。

メモリ制限の切り替え:

- `resources.enforce_mem`(既定は無効)で持つ。`qjob admin set-resources --enforce-mem on|off` と `PUT /resources` で変える。
- 変更は以後に起動するジョブに効く。
- cgroup が使えない状態で有効にしようとしたら、API は拒否する。DB では有効なのに起動時に cgroup が使えなければ、エラーログを出して無効として動く。実際に効いているかは `GET /resources` と `qjob resources` で分かるようにする。

cgroup を使うかどうかは能力で判定する。自分の cgroup が委譲されていて書き込めれば使い、そうでなければ使わない。root かどうかでは決めない。コントローラも個別に見る。`cpuset` が委譲されていなければ CPU 固定は `sched_setaffinity` だけにし、`memory` が委譲されていなければメモリ制限は「使えない」と扱う。

cgroup がまったく使えないとき(systemd 外で起動、cgroup v1)は、CPU 固定は `sched_setaffinity` だけ、強制終了はプロセスグループへのシグナルで行う。

### 7.6 pidfd

子プロセスの終了待ちは tokio に任せる(Linux では pidfd を使う)。シグナルは自分がまだ回収していない子にだけ送るので、PID 再利用の競合は起きない。実装時に tokio の挙動を確認すること。

### 7.7 systemd

`qjob admin install` は 1 つのユニット `qjob.service` を生成する。

```ini
[Unit]
Description=qjob daemon (API server and job scheduler)
After=network.target postgresql.service

[Service]
Type=notify
ExecStart=<qjob の絶対パス> [--env-file <path>] admin daemon <オプション>
Restart=on-failure
RestartSec=5
Delegate=yes
DelegateSubgroup=daemon
KillMode=mixed
TimeoutStopSec=30

[Install]
WantedBy=multi-user.target
```

- `admin up` / `admin down` はこのユニットを開始・停止する。
- `admin install` は、Python 版のユニット(`qjob-server.service`、`qjob-scheduler.service`)が残っていたら中断し、先に `admin uninstall` を実行するよう案内する。
- `admin uninstall` は新旧両方のユニットを止めて削除する。
- sd_notify では `READY=1`、`STOPPING=1`、`STATUS=`(実行中と待機中の件数)を送る。

## 8. データベース【決定: 引き継いで改良】

マイグレーションは sqlx の内蔵機能で管理する。

### 8.1 適用のしかた【決定: 明示コマンドのみ】

適用するのは `qjob admin migrate` だけである。デーモンと `admin create-token` は適用せず、スキーマが最新でなければ案内を出して終了する。

`qjob admin migrate` の動作:

1. 接続先(ホストと DB 名。パスワードは出さない)と、未適用のマイグレーションを表示する。
2. 確認を求める。`--yes` で省略できる。
3. スケジューラのアドバイザリロックを取ってから適用する。取れなければ、スケジューラが動いているので中断する。
4. Python 版の DB(テーブルはあるが sqlx の管理表がない)に対しては、元に戻せないことを明示する。その DB にほかのセッションが接続していれば中断する。ロックを取らない Python 版 API サーバーが残っている場合を拾うためで、`--force` で続行できる。

### 8.2 マイグレーションの内容

本番 DB のスキーマは 2026-12-05 に読み取り専用で確認した。v1.4.0 の `create_all` が作る形と完全に一致し、ジョブ 245 件はすべて 12 桁の 16 進 ID で終了状態だった。確認したスキーマは `2026-12-05-legacy-schema-v1.4.0.sql` に保存してあり、移行テストの出発点に使う。

**0001 ベースライン。** v1.4.0 のスキーマを `IF NOT EXISTS` で定義する。新規 DB でも v1.4.0 の DB でも同じ状態になる。`resources` の既定行がなければ作る。

**0002 改良。**

| 対象 | 変更 |
| --- | --- |
| `jobs.assigned_cpus` / `assigned_gpus` | JSON 文字列から `integer[]` へ |
| `resources.gpu_ids` | JSON 文字列から `integer[]` へ(管理者が入力した順を保つ)。空で `total_gpus > 0` の行は `0..N-1` に展開する |
| `resources.total_gpus` | 削除(`gpu_ids` の長さから導出) |
| `resources.used_cpus` / `used_gpus` / `used_mem_mb` | 削除(ジョブから導出) |
| `resources.enforce_mem` | 追加。`boolean`、既定 `false` |
| `jobs.fail_reason` | 追加。`text`、NULL 可 |
| `jobs.status` | `text` のまま CHECK 制約を付ける |

- 終了したジョブの割り当ては消さずに履歴として残す【提案】。使用量は `running` / `cancelling` だけから導出するので支障はない。
- 0002 の適用後は Python 版に戻せない。切り替え前に `pg_dump` を取る手順を README に書く。
- `QJOB_DB_URL` は現行の `.env` をそのまま使えるようにする。`postgresql+psycopg://` の `+psycopg` を取り除いて解釈する。
- 接続はプールを常に使う。上限は `QJOB_DB_POOL_SIZE`(既定 5)。`QJOB_DB_POOL_ENABLED` と `QJOB_DB_MAX_OVERFLOW` は受け取って無視する。
- sqlx のマクロ用に `.sqlx/` のオフラインメタデータをコミットする。ビルドに DB は要らない。

## 9. REST API

エンドポイントは現行と同じ。

| メソッド | パス | 用途 |
| --- | --- | --- |
| `POST` | `/auth/token` | トークン発行(管理者) |
| `POST` | `/jobs` | 投入 |
| `GET` | `/jobs` | 一覧 |
| `GET` | `/jobs/{job_id}` | 取得 |
| `DELETE` | `/jobs/{job_id}` | キャンセル |
| `GET` | `/jobs/{job_id}/log` | ログ末尾 |
| `GET` | `/resources` | 資源の状況 |
| `PUT` | `/resources` | 資源設定の更新(管理者) |
| `GET` | `/health` | 生存確認(認証なし) |
| `GET` | `/openapi.json`、`/docs` | OpenAPI 3.1 の仕様と文書 UI |

- 応答の JSON は現行のフィールドをすべて保つ。追加は `JobResponse.fail_reason` と、`ResourceResponse` のメモリ制限の状態だけ。
- エラーは RFC 9457 の `application/problem+json` で返す【決定】。`detail` に現行と同じ文言を入れるので、`detail` を読むだけのクライアントは動き続ける。ステータスコードは現行と同じにする。
- TLS: `--tls-cert` と `--tls-key`(または `QJOB_TLS_CERT` / `QJOB_TLS_KEY`)を与えると HTTPS で待ち受ける。TLS 1.3 のみを許可し、ALPN で HTTP/2 と HTTP/1.1 を選ぶ。与えなければ現行どおり平文で、既定は `127.0.0.1:8000`。
- クライアントは `QJOB_API_URL` が `https://` なら TLS を使う。私設 CA は `QJOB_CA_CERT` で指定する。

## 10. CLI

コマンド体系は現行の README のとおりとする。違いは次のとおり。

| 項目 | 現行 | Rust 版 |
| --- | --- | --- |
| デーモン起動 | `admin serve` と `admin scheduler` | `admin daemon` に一本化【提案: 名称】 |
| スキーマの作成・更新 | 起動時に暗黙に作成 | `admin migrate` で明示的に適用(§8.1) |
| `--workers` | uvicorn のプロセス数 | 廃止 |
| `admin set-resources` | — | `--enforce-mem on\|off` を追加 |
| `admin daemon` / `admin install` | — | `--tls-cert` / `--tls-key` を追加 |
| `dash` | 起動時に DB へ接続する | API だけを使う。`QJOB_DB_URL` は不要【提案】 |
| シェル補完 | typer の仕組み | `qjob completions <shell>` で生成 |
| バージョン | 1.4.0 | 2.0.0【提案】 |

- 表の出力(`status`、`resources` など)は、現行と同じ列と情報を保つ。文字単位での一致は求めない。
- ダッシュボードは現行と同じ区画にする(ヘッダ、Resources と Statistics、Running、Queued、Recently Completed、フッタ)。`q` でも終了できる。
- `submit` は現行と同じく、送信前に手元でスクリプトを検証する。
- `admin create-token` は現行と同じく root が DB に直接書き、対象ユーザーの `~/.config/qjob/token` に保存する。

## 11. 設定

環境変数は現行のものをすべて受け付ける(`QJOB_DB_URL`、`QJOB_API_URL`、`QJOB_TOKEN_PATH`、`QJOB_ADMIN_USERS`、`QJOB_JOB_PATH`、`QJOB_DB_POOL_*`)。追加は `QJOB_TLS_CERT`、`QJOB_TLS_KEY`、`QJOB_CA_CERT`。

`--env-file`(既定 `.env`)は、あれば読み込み、既存の環境変数は上書きしない。

ログは tracing で出す。systemd 配下では journald に構造化して送り、それ以外では標準エラーに出す。水準は `--log-level` で決める。

## 12. テストと検証

- **移植の基準**: Python 版のテスト(377 件)を一覧にし、各ケースに Rust 側の対応を付ける。移さないものには理由を書く。
- **純粋ロジック**(`qjob-core`): rstest でパラメータ化する。proptest で不変条件を確かめる(資源を超えて割り当てない、GPU は必ず連続ブロック、同じ ID を二重に割り当てない)。
- **DB・API・スケジューラ**: `#[sqlx::test]` でテストごとに隔離 DB を作る。
- **表示**: ダッシュボードと表出力は insta のスナップショットで確かめる。
- **ランナー**: 現在のユーザーで実プロセスを起動して確かめる(walltime、キャンセル、終了コード、環境変数)。
- **移行**: 保存した v1.4.0 のスキーマに代表的な行を入れ、マイグレーションを適用して、値が正しく変換されることを確かめる。新規 DB からの適用も確かめる。
- **cgroup**: ユーザーセッションの委譲 cgroup(`systemd-run --user`)で確かめられる範囲は自動化する。このホストのユーザーセッションに委譲されるのは `cpu` / `memory` / `pids` なので、`memory.max`、`cgroup.kill`、`memory.events` は確かめられるが、`cpuset.cpus` は確かめられない。
- **root が要る経路**: `#[ignore]` のテストとスモークテスト手順を用意し、ユーザーに実行を依頼する。権限降格、`cpuset.cpus`、systemd ユニットがこれに当たる。

開発用 DB は、PostgreSQL 18 の `initdb` で作る専用クラスタを使う【提案】。本番とは別のポートとデータディレクトリにし、起動・停止のスクリプトをリポジトリに置く。テストは `DATABASE_URL` だけを読み、`QJOB_DB_URL` は読まない。実行ファイルを起動するテストは、`QJOB_` で始まる環境変数をすべて消してから必要なものだけを与える。

完成時に §2 の目標値を実測する。あわせて `cargo clippy`、`cargo fmt --check`、全テストの結果を示す。

## 13. 文書

README を Rust 版向けに書き直す(英語、現行の構成を踏襲)。インストール手順、Python 版からの移行手順、新しいオプション、変更点を含める。`examples/` のジョブスクリプトはそのまま残す。

Python 版からの移行手順の骨子:

1. 実行中ジョブがないことを確かめる。
2. Python 版の 2 つのサービスを止める。
3. `pg_dump` でバックアップを取る。
4. `qjob admin migrate` でスキーマを更新する。
5. `qjob admin uninstall` で旧ユニットを消し、`qjob admin install` で新ユニットを入れる。
6. `qjob admin up` で起動する。

新規導入の手順は、`qjob admin migrate`、`admin create-token`、`admin install`、`admin up`、`admin set-resources` の順になる。

## 14. 実装者に任せること

- 各クレート内のモジュール構成、エラー型の細部、tokio のスレッド数。
- 表とダッシュボードの細かな体裁。
- Problem Details の `type` の値(既定は `about:blank`)。
- ジョブ ID の動的なシェル補完を入れるかどうか(静的な補完は必須)。
- MSRV の値、リリースプロファイルの調整。
