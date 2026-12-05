# qjob Rust 実装 設計書

- 日付: 2026-12-05(同日改訂: ジョブの存続、NUMA 配置、ログアウト対策、メモリ制限の既定、スキーマ新設)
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
- デーモンを再起動・更新・異常終了させても、実行中のジョブは止まらない【決定】。起動時に、実行中・終了済み・行方不明のジョブを照合する。
- CPU と GPU を NUMA ノードの構造を踏まえて割り当てる【決定】。
- メモリ制限を既定で有効にする【決定】。要求量を超えたジョブは OOM で終了する。
- SSH ログアウトでジョブが止まる現象について、疑わしい箇所に先回りして対処する【決定】。
- 待ち行列の扱い(優先度 aging、EASY バックフィル、連続 GPU ブロック)は Python 実装と同じにする。NUMA ノードが 1 つで SMT のないホスト(本番ホストが該当)では、割り当てる ID も Python 実装と一致する。
- §1 の次世代規格に対応する。
- 目標値【提案】: デーモンのアイドル時 RSS 50 MB 以下、ジョブ監視プロセス 1 個あたり RSS 5 MB 以下、`qjob status` の所要時間 20 ms 以下(ローカル API 相手)。完成時に実測して報告する。

### 非ゴール

- 複数ノード対応、HTTP/3。
- ホストの再起動をまたいだジョブの生存。
- 旧 DB のデータ(ジョブ履歴、トークン、資源設定)の引き継ぎ(§8)。
- NUMA の手動設定、メモリの NUMA 拘束(`cpuset.mems`)、P コアと E コアの区別。
- GPU メモリの制限、cgroup によるデバイスアクセス制御。GPU の割り当ては現行どおり `CUDA_VISIBLE_DEVICES` による。
- スクリプト本体のアップロードや投入時の複製、トークン失効コマンド、systemd watchdog。
- Linux 以外の OS。

### アンチゴール

- 開発・テストが本番の DB やサービスに触れること。このホストでは Python 版が本番稼働しており、開発シェルの `QJOB_DB_URL` は本番を指している。
- `rust_impl` ブランチに Python 実装が入ること。
- `unsafe` が指定の 1 箇所以外に広がること。
- Python 版の長い docstring を引き写すこと。

## 3. 制約

- Rust 2024 edition、安定版ツールチェーン(手元は rustc 1.100.1)。
- 対象 OS は Linux 5.14 以降(`cgroup.kill` が要る)。本番ホストは Linux 7.0、cgroup v2、systemd 259、PostgreSQL 18。
- systemd は cgroup v2(unified)で動いていること。確認は 259 で行った。254 で入った `DelegateSubgroup=` には頼らない。
- デーモンは root で動かす前提。非 root でも起動でき、その場合は権限降格を省く(現行と同じ)。cgroup を使うかどうかは root かどうかではなく、ジョブ用 cgroup に書き込めるかで決める(§7.7)。
- 設計者の環境では sudo が使えない。root が必要な経路(権限降格、`cpuset.cpus`、systemd のシステムユニット、`admin install`)は自動テストできないので、手順書つきのスモークテストを用意し、ユーザーに実行を依頼する。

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
| `#QJOB` の字句解析 | 自前の実装(Python の `shlex.split` と同じ規則) | 提案 |
| シリアライズ | serde / serde_json | 提案 |
| ダッシュボード | ratatui 0.30 + crossterm 0.29 | 提案 |
| 表出力 | 自前の固定幅整形(Python 版の表示と桁をそろえるため。comfy-table は使わない) | 提案 |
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
- `#QJOB` の字句解析に shlex クレートは使わない。このクレートは `#` で始まるトークンをコメントとみなすので、複数行をつないだあとの残りのディレクティブを黙って捨ててしまう。

## 5. 検討した方式

### 5.1 プロセス構成

| 案 | 内容 | 長所 | 短所 |
| --- | --- | --- | --- |
| A. 単一デーモン | API とスケジューラを 1 プロセスに統合し、プロセス内通知で連携する | ポーリングが不要で即時に反応する。プロセスと DB 接続が 1 系統になる | `admin serve` / `admin scheduler` が 1 コマンドになる。API だけの再起動ができない |
| B. 2 プロセス・忠実移植 | 現行どおり別プロセスにし、DB ポーリングで連携する | 運用手順が変わらない | 最大 2 秒の遅延と DB 負荷が残る |
| C. 2 プロセス + LISTEN/NOTIFY | 構成は B のまま、PostgreSQL の通知で起こす | 運用を変えずに即時性を得る | 通知用の常時接続と再接続処理が増える |

**A を採用する【決定】。** 高速化とメモリ削減という目的に最も合う。

### 5.2 ジョブをデーモンから切り離す方式

デーモンの再起動でジョブを止めないために、ジョブの面倒を誰が見るかを 3 案で比べた。

| 案 | 内容 | 長所 | 短所 |
| --- | --- | --- | --- |
| A. 監視プロセス + ジョブ用ユニット | ジョブごとに小さな監視プロセスを置き、デーモンとは別の systemd ユニットの cgroup に入れる | デーモンがいなくても walltime の強制と結果の記録が続く。cgroup の直接操作と nix による権限降格という既存の決定を保てる。依存が増えない | プロセスがジョブの数だけ増える。ユニットが 2 つになる |
| B. systemd の一時ユニット | ジョブを D-Bus 経由で一時ユニットとして起動し、監視を systemd に任せる | 監視のコードを書かずに済む | D-Bus クライアントの依存が増える。権限降格、cgroup、ログファイルの開き方が systemd 任せになり、既存の決定を覆す。systemd のない環境で動かない |
| C. 単一ユニットで `KillMode=process` | ジョブをデーモンと同じユニットに残す | 構成が最小 | 制限が消える(下記)。デーモン停止中に終わったジョブの終了コードを取れない |

**A を採用する【提案】。** C は実機で確かめて退けた。systemd 259 はユニットの起動時に配下の cgroup コントローラを無効にするので、生き残ったジョブの `memory.max` と `cpuset.cpus` が再起動のたびに消える(付録 A)。

## 6. 全体構成

### 6.1 ワークスペース【提案】

リポジトリ直下を Cargo ワークスペースにし、`crates/` 以下に分ける。

| クレート | 役割 | I/O |
| --- | --- | --- |
| `qjob-core` | ドメインの純粋ロジック。ディレクティブ解析、単位(メモリ・walltime・優先度)、トポロジのモデル、配置(§7.4)、スケジューリング計画 | なし |
| `qjob-api` | REST の送受信型(serde + utoipa)。サーバーとクライアントで共有 | なし |
| `qjob-db` | sqlx のプール、マイグレーション、クエリ | DB |
| `qjob-spawn` | 子プロセスの起動(`pre_exec` の登録)。`unsafe` を含む唯一のクレート | プロセス |
| `qjob-supervisor` | ジョブ監視プロセスの本体(§7.5)。同期コードで書き、tokio を使わない | プロセス・cgroup |
| `qjob-daemon` | axum の API、スケジューラ、ジョブ管理(監視プロセスの起動と照合)、トポロジの検出、sd_notify | DB・プロセス |
| `qjob-client` | reqwest による API クライアント | HTTP |
| `qjob`(`crates/qjob-cli`) | 実行ファイル `qjob`。clap のコマンド、表出力、ダッシュボード、systemd ユニットの生成 | すべて |

実行ファイルは現行と同じく `qjob` 1 つにする。デーモンは `qjob admin daemon`、監視プロセスは隠しコマンド `qjob internal supervise` で起動する。監視プロセスの RSS が目標を超える場合は、小さな別バイナリに分ける。完成時の実測は RSS 6.7 MB(そのプロセスだけが使う分は 0.8 MB)で目標の 5 MB を超えたが、分けない【決定】。分けても減るのは全監視プロセスが共有するページだけで、導入と更新が複雑になるためである。

### 6.2 `unsafe` の扱い【決定】

- `qjob-spawn` 以外のすべてのクレートで `unsafe_code = "forbid"` とする。
- `forbid` は内側から緩められないので、`unsafe` は専用の小さなクレート `qjob-spawn` に隔離する。このクレートだけ `deny` とし、`pre_exec` を登録する 1 ブロックにだけ許可を付ける。
- `pre_exec` のクロージャは fork 後に走るので、システムコールだけを呼ぶ。メモリ確保やロック取得をしない。必要な値(uid、gid、補助グループ、CPU 集合、ファイル記述子、パスの `CString`)はすべて fork 前に用意する。

### 6.3 コード規約【決定】

- コメントは rustdoc の規約に従う(`///` と `//!`、1 行目は要約、必要なときだけ `# Errors` / `# Panics` / `# Safety`)。
- 長く書かない。エッセンスだけを簡潔に書く。自明なコードにはコメントを付けない。
- lint は clippy の `all` と `pedantic` を警告にし、公開項目には `missing_docs` を警告にする【提案】。

## 7. デーモンとジョブ監視プロセス

```text
 CLI ─HTTP─▶ ┌────────── qjob admin daemon(qjob.service)──────────┐
             │ API (axum) ─通知─▶ スケジューラ ─起動─▶ ジョブ管理     │
             └─────┬───────────────────┬──────────────────┬────────┘
                   ▼                   ▼                  │ 起動・SIGTERM・終了待ち(pidfd)
                  PostgreSQL(状態の正本)                   ▼
             ┌────────── qjob-jobs.service(cgroup を委譲)──────────┐
             │ supervisor/  監視プロセス(ジョブごとに 1 つ)          │
             │ job-<id>/    ジョブ本体(bash とその子孫)              │
             └─────────────────────────┬──────────────────────────┘
                                       ▼
                      状態ディレクトリ(ジョブごとの起動指示と結果)
```

デーモンが止まっても、監視プロセスとジョブは別ユニットの cgroup にいるので動き続ける。

### 7.1 起動と停止

起動時の順序:

1. `.env` と環境変数を読む。
2. DB に接続し、スキーマが最新かを確かめる。古い、または未知の版なら、`qjob admin migrate` を案内して終了する。デーモンはマイグレーションを適用しない(§8)。
3. アドバイザリロック `pg_try_advisory_lock(0x716A6F62)` を専用接続で取る。取れなければ終了する。Python 版と同じキーなので、同じ DB を使う Python 版スケジューラとの同時稼働も防げる。
4. ジョブ用 cgroup を確かめ(§7.7)、トポロジを検出する(§7.4)。`--job-cgroup` が指定されているのに使えなければ、エラーで終了する。
5. `running` / `cancelling` のジョブを照合する(§7.6)。
6. リッスンを開始し、`READY=1` を通知する。

停止時(SIGTERM / SIGINT)の順序:

1. `STOPPING=1` を通知し、新規接続の受け付けをやめる。
2. スケジューラを止める。起動途中の監視プロセスがあれば、起動が済むのを待つ。
3. ロックを解放して終了する。**ジョブには触れない。**

設定の誤り(スキーマが古い、`--job-cgroup` が使えない)では専用の終了コードで終わり、systemd に再起動させない(§7.9)。

### 7.2 API

- エンドポイントと JSON の形は現行と同じ(§9)。
- 認証は Bearer トークン。トークンの SHA-256 hex を `tokens` から引く。
- 管理者の判定は現行と同じ。`QJOB_ADMIN_USERS`(既定 `root`)に含まれるか、OS グループ `qjob_admin` に属すること。
- 認可の規則は現行と同一にし、Python 版のテストケースを移して固定する。

### 7.3 スケジューラ

イベント駆動にする。次のいずれかで起きて 1 回分の計画を立てる。

- ジョブの投入、キャンセル、終了
- 資源設定の更新
- 定期再評価。`--poll-interval` で指定し、既定は 30 秒【提案】。aging による順位の変動を拾い、照合(§7.6)を回すために残す。現行の既定は 2 秒だが、イベントで即時に起きるので延ばす。

計画は `qjob-core` の純粋関数にする【提案】。入力は現在時刻、資源設定、トポロジ、実行中ジョブ、待機ジョブ、空きスロット数。出力は起動するジョブと割り当て(CPU ID、GPU ID)の列、および満たせないジョブの集合。

待ち行列の扱いは Python 版 `qjob/core/scheduler.py` の `_tick` と同じにする。

- 実効優先度は `min(100, 優先度 + 5 × 待ち時間[h])`。実効優先度の降順、投入時刻の昇順に並べる。
- 現在の設定では決して満たせないジョブは飛ばす。警告ログは `Skipping job <id>` で始め、同じジョブについては状態が変わるまで 1 回だけ出す。
- 先頭から順に起動する。先頭が入らなければ予約ウィンドウを見積もり、walltime が「ウィンドウ × 0.9」以下の後続ジョブだけをバックフィルして、その回を終える。
- ジョブが入るかどうかは数で決める。空き CPU 数、空きメモリ、長さの足りる連続 GPU 区間があれば入る。どの ID を選ぶかは §7.4 が決める。
- 同時実行数は `--max-workers`(既定 64)で抑える。

使用量は `resources` 行のカウンタで持たず、`running` / `cancelling` のジョブの割り当てから毎回導出する【提案】。

1 回の処理は 1 トランザクションで行い、`resources` 行を `FOR UPDATE` でロックする。ジョブを `running` にして割り当てを書き込み、コミット後に監視プロセスを起動する。

### 7.4 NUMA を踏まえた配置【決定: NUMA 対応 / 規則は提案】

**トポロジの検出。** デーモンの起動時に sysfs から読む。

| 対象 | 読む場所 |
| --- | --- |
| NUMA ノードと所属 CPU、ノード間距離 | `/sys/devices/system/node/node*/cpulist`、`distance` |
| 物理コア(同じコアの論理 CPU) | `/sys/devices/system/cpu/cpu*/topology/core_cpus_list` |
| GPU の所属ノード | NVIDIA GPU を PCI アドレス順に並べた順位を GPU ID とし(`/proc/driver/nvidia/gpus/`)、`/sys/bus/pci/devices/<アドレス>/numa_node` を読む |

- GPU ID の対応は、qjob が既定にしている `CUDA_DEVICE_ORDER=PCI_BUS_ID` の番号と一致する。
- 所属が分からないときは安全側に倒す。ノードが 1 つならすべてそこに属するとみなす。ノードが複数あって GPU の所属が不明なら、その GPU は「ノード不問」とする。設定された CPU ID が検出結果になければ、最初のノードに入れて警告を出す。
- 検出結果は `GET /resources` と `qjob resources` で見られるようにする。

**配置。** `qjob-core` の純粋関数にする。入力はトポロジ、空いている CPU と GPU、要求(CPU 数 c、GPU 数 g)。NUMA は「どの ID を選ぶか」にだけ効き、§7.3 の判定と順序は変えない。局所性は努力目標とし、ローカルに空きがなくても他ノードの CPU を使って起動する【提案】。待たせるより走らせるほうが、全体の処理量が上がるため。

GPU ブロックの選び方(g ≥ 1)。空き GPU の連続区間に含まれる、長さ g のすべての窓を候補にする。次の順に比べ、最も小さいものを選ぶ。

1. 窓がまたぐ NUMA ノードの数。
2. ローカル CPU の不足数。`max(0, c − 窓のノードにある空き CPU 数)`。
3. 窓を含む空き区間の長さ(best fit。小さな空きから使い、大きな区間を残す)。
4. 窓が区間の端に接しているか(接しているものを優先。中央を取ると区間が 2 つに割れる)。
5. 開始 ID。

所属ノードが不明な GPU は、どのノードにも数えない。窓の GPU がすべて不明なら、1 と 2 は 0 とし、CPU は「CPU だけのジョブ」の規則で選ぶ。

CPU の選び方。

- **GPU ジョブ**: 窓のノードから取る。窓が複数ノードにまたがるときは GPU の枚数に比例して配分し(端数は最大剰余法、同点はノード ID の小さいほう)、足りない分は窓のほかのノードで補う。それでも足りなければ、ほかのノードから取る。順序は、窓のいずれかのノードへの最小距離が近い順、同じなら空きの多い順、ノード ID の順。
- **CPU だけのジョブ**: 空き GPU のそばの CPU を温存する。ノードごとに `温存分 = min(空き CPU 数, 空き GPU 数 × そのノードの 1 GPU あたり CPU 数)` を求める。1 GPU あたり CPU 数は、そのノードの管理対象の CPU 数を GPU 数で割って切り捨てた値で、GPU のないノードの温存分は 0 とする。1 ノードに収まるなら、収まるノードのうち(温存分への食い込み、割り当て後に残る空き、ノード ID)が最小のものを選ぶ。収まらなければ、空きの最も多いノードから始め、距離の近い順に足す。
- **ノード内**: 物理コア単位で、ID の小さい順に取る。全スレッドが空いているコアを先に使い、同じコアの論理 CPU は同じジョブにまとめる。別のジョブとコアを分け合うのは、ほかに空きがないときだけ。

例。2 ソケット × 48 コア、GPU 8 枚で、ノード 0 に CPU 0–47 と GPU 0–3、ノード 1 に CPU 48–95 と GPU 4–7 が付くとする。

| 状況 | 要求 | 割り当て |
| --- | --- | --- |
| 空の状態 | GPU 2、CPU 24 | GPU 0–1、CPU 0–23 |
| GPU 0–3 が使用中 | GPU 2、CPU 24 | GPU 4–5、CPU 48–71 |
| 空き GPU が 2–7 | GPU 4、CPU 48 | GPU 4–7、CPU 48–95(ノードをまたぐ 2–5 は選ばない) |
| 空の状態 | CPU 8 のみ | CPU 0–7(両ノードとも温存分に食い込むので、ノード ID で決まる) |

GPU 0–3 がノード 1 に付く機種では、空の状態からの GPU 2・CPU 24 の要求に GPU 0–1 と CPU 48–71 を割り当てる。

メモリの置き場所は拘束しない(`cpuset.mems` を書かない)。CPU を固定すれば、カーネルの既定の方針でローカルノードから確保される。厳密に拘束すると、ノードのメモリが尽きたときに OOM になる。

### 7.5 ジョブ監視プロセス

ジョブ 1 件につき 1 つ、`qjob internal supervise <ジョブ用ディレクトリ>` が動く。デーモンと同じ権限(本番では root)で動き、ジョブの cgroup の外にいる。だから、ジョブが OOM で全滅しても、ユーザーが自分のプロセスをすべて kill しても、結果を記録できる。

**状態ディレクトリ。** `--state-dir`(`QJOB_STATE_DIR`)で指定する。既定は root なら `/var/lib/qjob`、それ以外は `$XDG_STATE_HOME/qjob`(なければ `~/.local/state/qjob`)。権限は 0700。ジョブごとに `jobs/<job_id>/` を作り、次のファイルを置く。

| ファイル | 書き手 | 内容 |
| --- | --- | --- |
| `spec.json` | デーモン | 起動に必要な値一式(ユーザー、スクリプト、作業ディレクトリ、環境変数、CPU・GPU の割り当て、メモリ上限、walltime、ログのパス、cgroup の場所) |
| `supervisor.json` | 監視プロセス | boot ID、自分の PID とプロセス開始時刻、ジョブ本体の PID とプロセス開始時刻(起動後に追記) |
| `result.json` | 監視プロセス | 終了コード、開始・終了時刻、理由、OOM kill の回数、ピークメモリ |

`result.json` は一時ファイルに書いてから rename する。どのファイルも、フィールドの追加だけで拡張し、未知のフィールドは無視する。デーモンを更新しても、古い監視プロセスの結果を読めるようにするため。

**監視プロセスの流れ。**

0. デーモンは監視プロセスを起動するとき、fork した子を exec の前に `supervisor/` へ移し、新しいセッションにする(`qjob-spawn` の `pre_exec`)。監視プロセスがデーモンの cgroup にいる時間をなくし、デーモンの停止に巻き込まれないようにする。
1. `supervisor.json` を書く。
2. cgroup が使えるなら、`job-<id>/` を作って制限を書く(§7.7)。
3. ジョブ本体を起動し、その PID と開始時刻を `supervisor.json` に追記する。起動に失敗したら理由 `spawn` で結果を書いて終わる。
4. 本体の終了、walltime の超過、SIGTERM のいずれかを待つ。walltime を超えるか SIGTERM を受けたら、本体のプロセスグループに SIGTERM を送り、10 秒後に `cgroup.kill`(cgroup がなければ SIGKILL)で止める。待っている間、数秒おきにメモリ使用量を採取する(§7.7)。
5. 本体が終わったら、cgroup に残ったプロセスも終了させ【提案】、cgroup が空になるのを待つ(`cgroup.events` の `populated 0`)。現行は残ったプロセスが GPU を握り続けても検知できない。
6. `memory.events` を読み、cgroup を消し、`result.json` を書いて終了する。

本体がシグナルで終わったときは、自分宛ての SIGTERM が届いていないかを確かめてから理由を決める。ジョブ用ユニットの停止では、systemd が本体と監視プロセスの両方に SIGTERM を送り、本体のほうが先に終わることがある。

**ジョブ本体。** 挙動は Python 版 `qjob/core/runner.py` と同じにする。

- コマンドは `bash <script_path>`。作業ディレクトリは投入時の `workdir`、なければスクリプトの親ディレクトリ。
- 環境変数は現行と同じ規則で作る。デーモン固有の変数を除き、`HOME` / `USER` / `LOGNAME` / `SHELL` / `PATH`、`CUDA_VISIBLE_DEVICES`、`CUDA_DEVICE_ORDER`、`QJOB_JOB_ID` / `QJOB_JOB_NAME` / `QJOB_USER` を設定する。除外リストには、新設のデーモン設定変数と、セッションに結び付いた変数(§7.10)を加える。
- `PATH` の決め方は現行と同じ順(`QJOB_JOB_PATH`、ログインシェルの問い合わせ、`/etc/login.defs`、既定値。ユーザーごとにキャッシュ)。問い合わせの方法だけ変える(§7.10)。
- ログは現行と同じ場所に書く。スクリプトと同じディレクトリの `<script>.<job_id>.stdout.log` と `<script>.<job_id>.stderr.log`。
- 終了コードは現行と同じ表現にする。シグナルで終わった場合は負のシグナル番号。

子プロセスでは exec の前に、次の順で処理する(§6.2 の `pre_exec`)。

1. ジョブの cgroup に入る(cgroup が使えるとき)。
2. 新しいセッションを作る(`setsid`)。
3. 割り当てられた CPU に固定する(`sched_setaffinity`)。`taskset` コマンドへの依存はなくなる【決定】。
4. root のときは権限を落とす。`setgroups`(補助グループ)、`setgid`、`setuid` の順。
5. ログファイルを開き、標準出力と標準エラーにつなぐ。

**デーモン側の扱い。** デーモンは監視プロセスの pidfd を持ち、終了を待つ(§7.8)。終了したら `result.json` を読み、次の表で最終状態を決めて DB に書き、ジョブ用ディレクトリを消してスケジューラを起こす。

| 条件(上から順に判定) | 状態 | `fail_reason` |
| --- | --- | --- |
| DB の状態が `cancelling`(監視プロセスが消えていた場合も含む) | `cancelled` | — |
| 結果がなく、監視プロセスもいない | `failed` | `lost` |
| 理由が `spawn` | `failed` | `spawn` |
| 理由が `walltime` | `failed` | `walltime` |
| 外部からの SIGTERM で止められた(ホストの停止など) | `failed` | `terminated` |
| OOM kill があり、終了コードが 0 でない | `failed` | `oom` |
| 終了コードが 0 | `done` | — |
| それ以外 | `failed` | — |

`finished_at` には `result.json` の終了時刻を入れる。デーモン停止中に終わったジョブでも正しい時刻が残る。理由が `lost` か `spawn` のときは、監視プロセスのログの末尾を自分のログに写してから、ジョブ用ディレクトリを消す。

**キャンセル。** API がジョブを `cancelling` にしてコミットし、デーモンが監視プロセスに SIGTERM を送る。現行の「ジョブごとに 2 秒おきの DB ポーリング」はなくなる。`running` にした直後で監視プロセスの起動前のジョブにも、キャンセルが届くようにする。待機中のジョブは現行どおり即座に `cancelled` にする。

現行からの変更点【提案】:

- **ログファイルを権限降格のあとに開く。** 現行は root がユーザー指定の場所にファイルを作って所有者を変えるので、シンボリックリンクを置かれると任意のファイルを壊せる。ジョブのユーザーとして開けば起きない。副作用として、ユーザーが書き込めないディレクトリにあるスクリプトは起動に失敗する。
- **ログの読み出しを検査する。** `GET /jobs/{id}/log` では、シンボリックリンクをたどらずに開き、通常ファイルで所有者がジョブのユーザーであることを確かめる。root のデーモン経由で他人のファイルを読まれるのを防ぐ。
- **失敗理由とピークメモリを記録する。** `jobs.fail_reason` と `jobs.peak_mem_mb` を追加し、`qjob status <id>` と API の応答に出す。メモリ制限が既定で有効になるので、`--mem` を決める手がかりとしてピークを見せる(測り方は §7.7)。

### 7.6 照合

DB で `running` / `cancelling` のジョブと、実際の監視プロセスを突き合わせる。デーモンの起動時に全件を、定期再評価のたびに差分を調べる。

ジョブごとに、次の順で調べる。先に生死を確かめるのは、結果を書いて終了する瞬間と重なっても取り違えないため。

| 順 | 観測 | 判断 | 処置 |
| --- | --- | --- | --- |
| 1 | 監視プロセスが生きている | 実行中 | pidfd を持って監視を再開する。DB が `cancelling` なら SIGTERM を送り直す |
| 2 | 監視プロセスはいないが、`result.json` がある | 停止中に終了した | §7.5 の表で最終状態を記録する |
| 3 | 監視プロセスも結果もない | 行方不明 | 残ったプロセスを終了させ、§7.5 の表で記録する(`cancelling` なら `cancelled`、それ以外は `failed` で理由 `lost`) |

これとは別に、DB に対応のないジョブ用ディレクトリや `job-*` cgroup(取り残し)があれば、プロセスを終了させて消し、警告を出す。

- 監視プロセスが生きているかは、まず `pidfd_open` で pidfd を取り、そのうえで `supervisor.json` の boot ID とプロセス開始時刻(`/proc/<pid>/stat`)が一致し、pidfd がまだ終了を示していないことで判定する。PID の再利用とホストの再起動を取り違えない。
- 行方不明のジョブに残ったプロセスは、cgroup があれば `cgroup.kill` で止める。cgroup がなければ、`supervisor.json` にあるジョブ本体の PID と開始時刻で身元を確かめてから、そのプロセスグループにシグナルを送る。資源を空きとして扱うのは、止めたあとにする。
- 照合は、監視プロセスの起動や完了の処理と同時には走らせない(同じ処理系で直列に行う)。起動途中のジョブを行方不明や取り残しと取り違えないため。
- デーモンが `running` をコミットした直後に落ち、監視プロセスを起動できなかったジョブは `lost` になる。二重実行の恐れがあるので、自動では待ち行列に戻さない。
- 動作中のデーモンが、監視プロセスがまだないと分かっている段階でホスト側の理由(ジョブ用 cgroup がジョブを受け付けない、状態ディレクトリに書けない、監視プロセスを起動できない)で起動に失敗したときは、そのジョブと同じ回で未起動のジョブを待ち行列に戻し、エラーで終了する。ジョブ自身の理由(ユーザーがいない、起動時に解決したパスが UTF-8 でなく起動指示を符号化できないなど)の失敗は `failed`(`spawn`)とし、デーモンは動き続ける。どちらの場合も、そのとき `cancelling` のジョブは `cancelled` にする。
- 実行中に監視プロセスが結果を残さず消えた場合も、同じ規則で扱う。起動時と実行時で処理を分けない。

### 7.7 cgroup v2【決定: 直接操作、メモリ制限は既定で有効】

ジョブ用ユニット `qjob-jobs.service`(§7.9)に `Delegate=yes` を付け、その cgroup をデーモンに `--job-cgroup`(`QJOB_JOB_CGROUP`)で渡す。

```text
<ジョブ用 cgroup>/          cgroup.subtree_control: +cpuset +memory
  holder/                   ユニットの常駐プロセス
  supervisor/               全ジョブの監視プロセス
  job-<id>/                 ジョブ本体。cpuset.cpus、memory.max など
```

- デーモンは起動時に、必要なコントローラを有効にする。1 つずつ書き込む(まとめて書くと、1 つでも使えないときに全体が失敗する)。監視プロセスが `job-<id>` を作って消す。
- `cpuset.cpus` に割り当て CPU を書く。
- メモリ制限が有効なら、`memory.max` に要求量を書き、`memory.swap.max` を 0、`memory.oom.group` を 1 にする。上限を超えるとジョブ全体が終了する。一部のプロセスだけが消えて残りが固まる、という状態を作らない。
- 強制終了は `cgroup.kill` で行う。プロセスグループを抜けた子孫も確実に止まる。
- ピークメモリは、監視プロセスが数秒おきに `memory.stat` の `anon` と `shmem` の和を採取し、その最大値を記録する。`memory.peak` は使わない。ページキャッシュを含むので、ファイルを多く読むジョブでは上限に張り付き、必要量の目安にならない(付録 A)。

メモリ制限の切り替え:

- `resources.enforce_mem`(既定は有効)で持つ。`qjob admin set-resources --enforce-mem on|off` と `PUT /resources` で変える。
- 変更は以後に起動するジョブに効く。
- `memory` コントローラが使えない状態で有効にしようとしたら、API は拒否する。DB では有効なのに起動時に使えなければ、エラーログを出して制限なしで動く。実際に効いているかは `GET /resources` と `qjob resources` で分かるようにする。

利用者が知っておくべき点(README に書く):

- `--mem` を省いたジョブの要求量は現行と同じ 1 GB で、これがそのまま上限になる。
- ページキャッシュもジョブのメモリに数えるが、上限に達すると回収されるので、OOM にはならず I/O が遅くなる。
- tmpfs は回収できないので、OOM の原因になる。このホストは `/tmp` と `/dev/shm` が tmpfs なので、そこに書いたファイルの分がそのまま上限に効く。

cgroup を使うかどうかは、`--job-cgroup` の指定で決める。root かどうかでは決めない。

- 指定があれば必ず使う。その場所がない、または書き込めなければ、デーモンは起動しない。動作中に消えた場合(ジョブ用ユニットが止まった場合)は、エラーで終了する。systemd がデーモンを再起動し、`Requires=` によりジョブ用ユニットも作り直される。黙って制限なしで動くことはしない。
- コントローラは個別に見る。`cpuset` が使えなければ CPU 固定は `sched_setaffinity` だけにし、`memory` が使えなければメモリ制限は「使えない」と扱う。
- 指定がなければ(手で起動した場合など)cgroup を使わず、強制終了をプロセスグループへのシグナルで行う。この場合もジョブはデーモンの停止をまたいで生き残る。

### 7.8 pidfd

- 監視プロセスは、ジョブ本体の終了を pidfd で待つ。
- デーモンは、監視プロセスの終了を pidfd で待ち、SIGTERM も pidfd 経由で送る。自分が起動した監視プロセスの pidfd は起動時に取る。再起動をまたいだものは、先に `pidfd_open` で取ってから身元を確かめる(§7.6)。確かめてから取る順だと、その間に PID が再利用され得る。
- pidfd の操作には、nix または rustix の安全な API を使う。なければ `qjob-spawn` に置く。実装時に確認すること。

### 7.9 systemd

`qjob admin install` は 2 つのユニットを生成する。

```ini
# qjob-jobs.service: ジョブの入れ物
[Unit]
Description=qjob job container (cgroup for running jobs)

[Service]
Type=notify
ExecStart=<qjob の絶対パス> internal hold
Delegate=yes
OOMPolicy=continue
OOMScoreAdjust=-1000
KillMode=control-group
TimeoutStopSec=30
```

```ini
# qjob.service: デーモン
[Unit]
Description=qjob daemon (API server and job scheduler)
Requires=qjob-jobs.service
After=network.target postgresql.service qjob-jobs.service

[Service]
Type=notify
ExecStart=<qjob の絶対パス> [--env-file <path>] admin daemon --job-cgroup /sys/fs/cgroup/system.slice/qjob-jobs.service <オプション>
Restart=on-failure
RestartSec=5
RestartPreventExitStatus=78
KillMode=mixed
StateDirectory=qjob
StateDirectoryMode=0700
TimeoutStopSec=30

[Install]
WantedBy=multi-user.target
```

- `internal hold` は何もせず待つだけの常駐プロセスで、ユニットと cgroup を保つ。起動時に自分を子 cgroup `holder/` へ移してから `READY=1` を送る。ユニットの cgroup の直下にプロセスがいると、コントローラを有効にできないため。
- 常駐プロセスが死ぬと、systemd はジョブ用ユニットを止め、配下の全ジョブを終了させる(付録 A)。OOM の対象から外し(`OOMScoreAdjust=-1000`。効くのは常駐プロセスだけで、ジョブには及ばない)、それでも起きた場合はデーモンが検知して再起動する(§7.7)。
- デーモンは `KillMode=mixed` にする。停止時の SIGTERM はデーモン本体にだけ届く。
- 終了コード 78 は設定の誤りを表し、再起動しない。
- `admin up` は `qjob.service` を開始する(ジョブ用ユニットも一緒に起動する)。
- `admin down` は `qjob.service` だけを止める。ジョブは動き続け、待機中のジョブは次の起動まで待つ。`admin down --kill-jobs` はジョブ用ユニットも止め、全ジョブを終了させる【提案】。
- ホストの停止時は systemd がジョブ用ユニットを止める。監視プロセスは SIGTERM を受けてジョブを終了させ、結果を残す。次の起動でそのジョブは `failed`(`terminated`)になる。
- `admin install` は、Python 版のユニット(`qjob-server.service`、`qjob-scheduler.service`)が残っていたら中断し、先に `admin uninstall` を実行するよう案内する。
- `admin uninstall` は新旧すべてのユニットを止めて削除する。実行中のジョブがあれば確認を求める。
- sd_notify では `READY=1`、`STOPPING=1`、`STATUS=`(実行中と待機中の件数)を送る。

### 7.10 ログアウトの影響を受けないための対処【決定: 対処する / 中身は提案】

Python 版で「SSH をログアウトすると一時ディレクトリのファイルが消えてジョブが止まる」ことがあった。原因は特定できていない。このホストの設定と Python 版のコードから、疑わしい箇所を挙げて対処する。

| 疑わしい箇所 | 仕組み | 対処 |
| --- | --- | --- |
| logind の `RemoveIPC=yes`(このホストで有効) | ジョブは logind のセッションに属さない。ユーザーの最後のセッションが終わると、logind はそのユーザーが「完全にログアウトした」とみなし、所有する `/dev/shm` のファイルと System V IPC を消す。共有メモリを名前で開くプログラムや、`/dev/shm` に置いたデータを使うジョブが壊れる | `admin install` が logind の設定に `RemoveIPC=no` を追加し、logind に再読み込みさせる(`--no-logind-config` で省略可)。デーモンは起動時に実効値を調べ、有効なままなら警告を出す |
| 同じ契機での `/run/user/<uid>` の削除 | `XDG_RUNTIME_DIR` を指すディレクトリが消える | ジョブの環境から `XDG_*` をすべて除く(現行は一部だけ) |
| `PATH` の問い合わせに使う `runuser -l` / `su -l` | このホストでは PAM 経由で logind のセッションを作る。問い合わせが終わるとセッションも終わるので、ユーザーがログインしていないときは、デーモン自身が上記の削除を引き起こす | PAM を通さない。権限を落として、ユーザーのログインシェルを直接起動して問い合わせる |
| デーモンから引き継ぐ環境変数 | デーモンを手で起動した場合、そのセッションの `TMPDIR` などがジョブに渡り、ログアウトで消える場所を指す | `TMPDIR` / `TMP` / `TEMP` / `TEMPDIR`、`XDG_*`、`SSH_*`、`DISPLAY` などセッションに結び付いた変数を除外リストに加える |
| 一時ディレクトリに置いたスクリプト | qjob はスクリプトのパスだけを持ち、ログもその隣に書く。セッション終了時に掃除されるディレクトリ(ツールの作業用ディレクトリ、`/run/user/<uid>` など)にあると、スクリプトもログも消える | `submit` が、スクリプトか作業ディレクトリが `/tmp`、`/var/tmp`、`/dev/shm`、`/run`、`$TMPDIR`、`$XDG_RUNTIME_DIR` の下にあるとき警告を出す。投入は拒否しない |
| ジョブの置き場所 | 現行のジョブはスケジューラのサービスの cgroup にいる。ログアウトでは止まらないが、サービスの再起動で止まる | ジョブ用ユニットに分ける(§7.9) |

- 最も疑わしいのは `RemoveIPC` である。「ログアウトで一時ファイルが消える」という症状に合い、このホストで有効になっている。
- スモークテストに「SSH でログインしてジョブを投入し、ログアウトしてもジョブが完走する」手順を入れる。`/dev/shm` を使うジョブで確かめる。
- ユーザーごとに linger を有効にする方法も検討した。ユーザーマネージャが常駐するなど副作用が大きいので採らない。

## 8. データベース【決定: スキーマを新しく作る】

Python 版のスキーマを引き継がず、作り直す。旧 DB のデータ(ジョブ履歴、トークン、資源設定)は移さない【提案】。切り替え後にトークンを再発行し、資源設定を入れ直す。

### 8.1 置き場所と構成【提案】

テーブルは PostgreSQL のスキーマ `qjob` の中に作る。同じデータベースに Python 版のテーブル(`public` の下)が残っていても衝突せず、手を触れない。Python 版に戻すこともできる。`QJOB_DB_URL` は現行の `.env` をそのまま使える。

| テーブル | 列 |
| --- | --- |
| `qjob.tokens` | `username`(主キー。1 ユーザー 1 トークン)、`token_hash`(SHA-256 hex、一意)、`created_at` |
| `qjob.resources` | 常に 1 行。`total_cpus`、`gpu_ids integer[]`(管理者が入力した順)、`total_mem_mb`、`max_walltime_sec`、`enforce_mem boolean`(既定 `true`)、`updated_at` |
| `qjob.jobs` | `id`(12 桁の 16 進)、`username`、`name`、`script_path`、`workdir`、`status`、`fail_reason`、`req_cpus`、`req_gpus`、`req_mem_mb`、`walltime_sec`、`priority`、`submitted_at`、`started_at`、`finished_at`、`exit_code`、`assigned_cpus integer[]`、`assigned_gpus integer[]`、`peak_mem_mb`、`log_stdout`、`log_stderr` |

Python 版との違い:

- 配列は JSON 文字列ではなく `integer[]` で持つ。
- `resources` の使用量カウンタと `total_gpus` を持たない(ジョブと `gpu_ids` から導出する)。
- `jobs.pid` を持たない(監視プロセスの身元は状態ディレクトリにある)。
- `status` と `fail_reason` は `text` に CHECK 制約を付ける。時刻はすべて `timestamptz`。
- 予約語を避け、`user` 列は `username` にする。API の JSON は `user` のまま。
- 終了したジョブの割り当ては消さずに履歴として残す。
- 索引は、待機ジョブの取り出し、実行中ジョブの取り出し、ユーザー別・時刻順の一覧に合わせて張る。

### 8.2 適用のしかた【決定: 明示コマンドのみ】

マイグレーションは sqlx の内蔵機能で管理する。適用するのは `qjob admin migrate` だけである。デーモンと `admin create-token` は適用せず、スキーマが最新でなければ案内を出して終了する。

`qjob admin migrate` の動作:

1. 接続先(ホストと DB 名。パスワードは出さない)と、未適用のマイグレーションを表示する。
2. 確認を求める。`--yes` で省略できる。
3. スケジューラのアドバイザリロックを取ってから適用する。取れなければ、スケジューラが動いているので中断する。
4. `public` に Python 版のテーブルが残っていれば、手を触れなかったことと、不要になったら消せることを表示する。

`qjob admin migrate --check` は何も変更せず、接続できるか、スキーマを作る権限(データベースへの `CREATE`)があるか、未適用のマイグレーションは何かを報告する。ロックを取らないので、Python 版が動いている間に実行できる。権限がなければ、付与の方法を案内する。

そのほか:

- `QJOB_DB_URL` の `postgresql+psycopg://` は、`+psycopg` を取り除いて解釈する。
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

- 応答の JSON は現行のフィールドをすべて保つ。追加は次のとおり。
  - `JobResponse`: `walltime_sec`、`assigned_cpus`、`assigned_gpus`、`fail_reason`、`peak_mem_mb`(採取できなかったときは null)。現行の応答には割り当てた ID が含まれないので、配置の結果を確かめられるように足す
  - `ResourceResponse`: `enforce_mem`(設定)、`mem_enforced`(実際に効いているか)、`numa_nodes`(ノードごとの CPU・GPU と空き)
- エラーは RFC 9457 の `application/problem+json` で返す【決定】。`detail` に現行と同じ文言を入れるので、`detail` を読むだけのクライアントは動き続ける。ステータスコードは現行と同じにする。
- TLS: `--tls-cert` と `--tls-key`(または `QJOB_TLS_CERT` / `QJOB_TLS_KEY`)を与えると HTTPS で待ち受ける。TLS 1.3 のみを許可し、ALPN で HTTP/2 と HTTP/1.1 を選ぶ。与えなければ現行どおり平文で、既定は `127.0.0.1:8000`。
- クライアントは `QJOB_API_URL` が `https://` なら TLS を使う。私設 CA は `QJOB_CA_CERT` で指定する。

## 10. CLI

コマンド体系は現行の README のとおりとする。違いは次のとおり。

| 項目 | 現行 | Rust 版 |
| --- | --- | --- |
| デーモン起動 | `admin serve` と `admin scheduler` | `admin daemon` に一本化【提案: 名称】 |
| スキーマの作成・更新 | 起動時に暗黙に作成 | `admin migrate` で明示的に適用(§8.2) |
| `--workers` | uvicorn のプロセス数 | 廃止 |
| `admin daemon` | — | `--job-cgroup`、`--state-dir`、`--tls-cert` / `--tls-key` を追加 |
| `admin install` | ユニット 2 つ(API、スケジューラ) | ユニット 2 つ(デーモン、ジョブの入れ物)と logind の設定。`--no-logind-config`、`--tls-cert` / `--tls-key` を追加 |
| `admin down` | 全サービスを止め、ジョブも止まる | デーモンだけを止める。`--kill-jobs` でジョブも止める |
| `admin set-resources` | — | `--enforce-mem on\|off` を追加 |
| `submit` | — | 一時ディレクトリにあるスクリプトに警告を出す(§7.10) |
| `status <id>` | — | walltime、割り当てた CPU・GPU の ID、失敗理由、ピークメモリを表示する |
| `resources` | — | メモリ制限の状態と、ノードが複数あるときは NUMA ノードごとの内訳を表示する |
| `dash` | 起動時に DB へ接続する | API だけを使う。`QJOB_DB_URL` は不要【提案】 |
| シェル補完 | typer の仕組み。全ユーザーのジョブ ID を補完 | `qjob completions <shell>` が出すフックが Tab のたびに `qjob` に問い合わせる(clap_complete の動的補完、変数 `QJOB_COMPLETE`)。ジョブ ID は現在のユーザーのものだけ |
| バージョン | 1.4.0 | 2.0.0【提案】 |

- 表の出力(`status`、`resources` など)は、現行と同じ列と情報を保つ。文字単位での一致は求めない。
- ダッシュボードは現行と同じ区画にする(ヘッダ、Resources と Statistics、Running、Queued、Recently Completed、フッタ)。`q` でも終了できる。
- `submit` は現行と同じく、送信前に手元でスクリプトを検証する。
- `admin create-token` は現行と同じく root が DB に直接書き、対象ユーザーの `~/.config/qjob/token` に保存する。
- `internal supervise` と `internal hold` はヘルプに出さない。

## 11. 設定

環境変数は現行のものをすべて受け付ける(`QJOB_DB_URL`、`QJOB_API_URL`、`QJOB_TOKEN_PATH`、`QJOB_ADMIN_USERS`、`QJOB_JOB_PATH`、`QJOB_DB_POOL_*`)。追加は `QJOB_TLS_CERT`、`QJOB_TLS_KEY`、`QJOB_CA_CERT`、`QJOB_STATE_DIR`、`QJOB_JOB_CGROUP`。

`--env-file`(既定 `.env`)は、あれば読み込み、既存の環境変数は上書きしない。

ログは tracing で出す。systemd 配下では journald に構造化して送り、それ以外では標準エラーに出す。水準は `--log-level` で決める。監視プロセスのログは、ジョブ用ディレクトリのファイルに書く。

## 12. テストと検証

- **移植の基準**: Python 版のテスト(377 件)を一覧にし、各ケースに Rust 側の対応を付ける。移さないもの(使用量カウンタなど、なくなった仕組みのテスト)には理由を書く。
- **純粋ロジック**(`qjob-core`): rstest でパラメータ化する。proptest で不変条件を確かめる(資源を超えて割り当てない、GPU は必ず連続ブロック、同じ ID を二重に割り当てない、要求どおりの個数を返す)。
- **配置**: 合成したトポロジで確かめる。§7.4 の例、SMT あり、GPU の所属が不明な場合を含める。所属不明の GPU、端数の出る配分、距離が同じノードも含める。SMT のない単一ノードでは Python 版の規則(最短区間の先頭、CPU は ID の小さい順)と結果が一致することを、参照実装との比較で proptest にかける。
- **トポロジの検出**: sysfs を模したディレクトリを読ませて確かめる(読む場所の根を差し替えられるようにする)。
- **DB・API・スケジューラ**: `#[sqlx::test]` でテストごとに隔離 DB を作る。マイグレーションは新規 DB への適用と再実行を確かめる。
- **表示**: ダッシュボードと表出力は insta のスナップショットで確かめる。
- **監視プロセス**: 現在のユーザーで実プロセスを起動して確かめる(終了コード、walltime、SIGTERM、環境変数、結果ファイル)。
- **ジョブの存続と照合**: デーモンを止めてもジョブが続くこと、再起動後に監視を再開すること、停止中に終わったジョブの結果を拾うこと、監視プロセスを SIGKILL すると `lost` になり、ジョブ本体のプロセスも残らないことを確かめる。cgroup なしでも成り立つので、通常のテストとして回す。
- **cgroup**: ユーザーマネージャ配下に委譲付きの一時ユニットを作り、テスト自体もその配下で動かす(非 root では、cgroup をまたぐ移動に共通祖先への書き込み権が要る)。このホストのユーザーセッションに委譲されるのは `cpu` / `memory` / `pids` なので、`memory.max`、`memory.oom.group`、`memory.events`、`memory.stat`、`cgroup.kill` は確かめられるが、`cpuset.cpus` は確かめられない。
- **root が要る経路**: `#[ignore]` のテストとスモークテスト手順を用意し、ユーザーに実行を依頼する。権限降格、`cpuset.cpus`、システムユニット、デーモン再起動と `systemctl daemon-reexec` をまたいだ制限の維持、常駐プロセスが死んだあとの復旧、logind の設定、SSH ログアウト(§7.10)がこれに当たる。

開発用 DB は、PostgreSQL 18 の `initdb` で作る専用クラスタを使う【提案】。本番とは別のポートとデータディレクトリにし、起動・停止のスクリプトをリポジトリに置く。テストは `DATABASE_URL` だけを読み、`QJOB_DB_URL` は読まない。実行ファイルを起動するテストは、`QJOB_` で始まる環境変数をすべて消してから必要なものだけを与える。状態ディレクトリもテストごとに一時ディレクトリを使う。

完成時に §2 の目標値を実測する。あわせて `cargo clippy`、`cargo fmt --check`、全テストの結果を示す。

## 13. 文書

README を Rust 版向けに書き直す(英語、現行の構成を踏襲)。インストール手順、Python 版からの移行手順、新しいオプション、変更点、メモリ制限の注意(§7.7)を含める。`examples/` のジョブスクリプトはそのまま残す。

Python 版からの移行手順の骨子:

1. `qjob admin migrate --check` で、接続と権限を事前に確かめる。
2. 実行中と待機中のジョブがないことを確かめる。待機中のジョブは引き継がれない。Python 版の 2 つのサービスを止める。
3. `qjob admin migrate` で新しいスキーマを作る(Python 版のテーブルは残る)。
4. `qjob admin uninstall` で旧ユニットを消し、`qjob admin install` で新ユニットを入れる。
5. `qjob admin up` で起動し、`qjob admin set-resources` で資源設定を入れ直す。
6. `qjob admin create-token` で各ユーザーのトークンを発行し直す。
7. 問題がなければ、Python 版のテーブルを消す。

新規導入の手順は、`admin migrate`、`admin install`、`admin up`、`admin set-resources`、`admin create-token` の順になる。

リポジトリの外にある利用者向けの手引き(Claude Code 用の qjob スキルなど)も、メモリ制限と失敗理由に合わせた更新が要る。実装の完了時に変更点をまとめて提案する。

## 14. 実装者に任せること

- 各クレート内のモジュール構成、エラー型の細部、tokio のスレッド数。
- 表とダッシュボードの細かな体裁。
- Problem Details の `type` の値(既定は `about:blank`)。
- ジョブ ID の動的なシェル補完を入れるかどうか(静的な補完は必須)。
- MSRV の値、リリースプロファイルの調整。
- 監視プロセスの待ち合わせの書き方(pidfd と signalfd の poll、またはスレッド)。
- `spec.json` などのフィールド名、索引の細部、sqlx の管理表の置き場所。
- logind の実効設定の調べ方と再読み込みの方法(このホストの logind は `Type=notify-reload`)。

## 付録 A. 実機で確かめたこと

2026-12-05 に、このホスト(Ubuntu 26.04、Linux 7.0、systemd 259)のユーザーマネージャ配下で確かめた。

1. **単一ユニット + `KillMode=process` は使えない。** `Delegate=yes` のサービスを止めても子 cgroup のプロセスは残る。しかし次にユニットを起動した時点で、systemd がユニットの `cgroup.subtree_control` を空にし、子 cgroup の `memory.max` と `pids.max` が消える。
2. **2 ユニット構成は制限を保つ。** デーモン側の restart、stop、SIGKILL、`daemon-reload`、無関係なユニットの起動をまたいで、ジョブ用ユニット配下のプロセスと `memory.max` が変わらない。別ユニットのプロセスが、ジョブ用ユニットの子 cgroup へ自分を移せる。ジョブ用ユニットを止めると、`Requires=` によりデーモンも止まり、配下のプロセスはすべて終了する。
3. **OOM はジョブの中で完結する。** `Delegate=yes` のユニットは `OOMPolicy` の既定が `continue` である。`memory.max` と `memory.oom.group=1` を設定した子 cgroup で上限を超えると、その cgroup の全プロセスが終了し、`memory.events` の `oom_kill` と `oom_group_kill` が増える。ユニットと隣の子 cgroup は影響を受けない。`memory.peak` と `cgroup.kill` も使える。
4. **非 root での cgroup 移動には条件がある。** 移動元と移動先の共通祖先に書き込み権が要る。ログインセッションのシェルからユーザーマネージャ配下へは移せない。
5. **logind の設定。** `RemoveIPC=yes`、`KillUserProcesses=no`、linger なし。`/etc/pam.d/runuser-l` は `pam_systemd` を含む。`/tmp` と `/dev/shm` は tmpfs。
6. **常駐プロセスが死ぬと全ジョブが終わる。** ジョブ用ユニットの常駐プロセスを SIGKILL すると、ユニットは failed になり、配下のプロセスすべてに SIGTERM が届いて cgroup が消える。`Requires=` で結ばれたデーモンは動き続ける(明示的な停止にしか反応しない)。
7. **cgroup の細部。** `cgroup.kill` の直後の `rmdir` は EBUSY になり、少し待つと成功する。`cgroup.subtree_control` に複数のコントローラをまとめて書くと、1 つでも使えないときに全体が失敗する。
8. **`memory.peak` はページキャッシュを含む。** 上限 300 MB の cgroup で 2.5 GB のファイルを読むと、`memory.peak` は上限に張り付き、`anon` は 2 MB、OOM は起きなかった。
9. **トポロジ。** NUMA ノードは 1 つ。論理 CPU は 20(P コア 0–7、E コア 8–19、SMT なし)。GPU 2 枚の `numa_node` は −1(不明)。
