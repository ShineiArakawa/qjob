# 資源の予約 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** GPU 番号・CPU 番号・メモリ量からなる領域を、ユーザー(複数可)のために期限付きで予約でき、スケジューラがその境界を守る機能を qjob に足す。

**Architecture:** 共有分と有効な予約を、それぞれ独立した「枠」として扱い、既存の `plan()` を枠ごとに 1 回ずつ実行する。予約の幾何(CPU 区画、番号の決定)、有効化の判定、枠の構成は `qjob-core` の純粋関数に置く。DB には予約とメンバーの表を足し、デーモンの 1 回の処理の中で期限切れ・有効化・枠ごとの計画を行う。

**Tech Stack:** 既存のまま(Rust 2024 / tokio / axum / sqlx / utoipa / clap / ratatui / jiff / rstest / proptest / insta)。新しい依存は足さない。

**Spec:** `docs/superpowers/specs/2026-12-05-reservations-design.md`(以下「設計書」。§ 番号はこの文書を指す)。土台は `docs/superpowers/specs/2026-12-05-rust-port-design.md`(以下「本体設計書」)。

## Global Constraints

- 作業場所は `/home/araka/tools/qjob_rust`(ブランチ `rust_impl`)。このブランチに Python のファイルを入れない。
- **本番に触れない。** 開発シェルの `QJOB_DB_URL` は本番 DB を指すので、読まず、表示せず、接続しない。テストは `DATABASE_URL` だけを読む。手で実行ファイルを動かすときは `scripts/dev-env.sh` を通す。
- **予約が 1 つもないとき、動作は今と変わらない。** 既存のテストは、期待値を変えずに通す。変えてよいのは、型の変更に伴う組み立て部分だけである。
- 利用者に見せる語は「reservation / 予約」。コード内のスケジューリング単位は「scope」。EASY バックフィルの見積もりは「backfill window / バックフィル ウィンドウ」と呼ぶ(Task 1 で呼び替える)。
- 固定値: 予約の状態は `pending` / `active`。モードは `admin`(既定)/ `self`。待ち理由は `reservation_pending` / `exceeds_reservation` / `exceeds_shared`。マイグレーションのファイル名は `0002_reservations.sql`。
- 予約の作成・変更・解放・期限切れ・有効化は、すべて `lock_resources` の行ロックを取ったトランザクションの中で行う。
- `unsafe_code = "forbid"` を保つ。コメントは rustdoc の規約で簡潔に書く。clippy の `all` と `pedantic`、`missing_docs` の警告を残さない。
- API の新しいフィールドには `#[serde(default)]` を付け、古いサーバーの応答でもクライアントが動くようにする。エラーは既存の `ApiError`(RFC 9457)で返す。
- SQL を足したら `scripts/sqlx-prepare.sh` で `.sqlx/` を作り直し、コミットに含める。
- 各タスクの最後に `scripts/check.sh`(fmt、sqlx の検査、clippy、全テスト)を通してからコミットする。コミットメッセージは英語の命令形 1 行とし、末尾に `Co-Authored-By: Claude Fable 5.2 <noreply@anthropic.com>` を付ける。push はしない。
- sudo は使えない。root が要る確認は `docs/smoke-test.md` に手順として書く。
- `README.md` / `docs/smoke-test.md` を直したら、同じ変更を `.ja.md` にも入れる。`~/.claude/skills/qjob/SKILL.md` には触れない。

## Review Focus

設計書が含意するが、放っておくとどのテストも踏まない入力と故障。上ほど起きやすい。各行のテストは、括弧内のタスクに入れてある。

1. **予約より前から待っていた、予約に収まらないメンバーのジョブ。** 予約のキューをせき止めず、`exceeds_reservation` と表示され、予約が消えれば共有キューで起動する(Task 4、Task 7、Task 9)。
2. **共有分が空になる予約。** すべての GPU や CPU が予約されても、計画も `GET /resources` もパニックせず、メンバーでないユーザーのジョブは `exceeds_shared` で待つ(Task 4、Task 9)。
3. **同時に届く、重なる作成要求。** 同じ GPU を取り合う 2 つの要求は、片方だけが成功し、もう片方は 409 になる。番号が二重に予約されることはない(Task 8)。
4. **期限の境目。** 過去の `--until` は 422 で拒否する。待機中のまま `--until` が来た予約は、同じ処理の中で有効化されずに消える(Task 7、Task 8)。
5. **管理対象のトポロジにない番号を持つ予約。** 検出結果が変わって予約の CPU 番号がトポロジから消えても、計画はパニックせず、残った番号だけを使う(Task 4)。

---

## File Structure

```text
crates/qjob-core/src/
  schedule.rs        変更: Limits を CPU 番号の集合に、PlanInput.slots、backfill_window
  topology.rs        変更: Topology::restricted
  reservation.rs     新規: 型、CPU 区画、番号の決定、塞いでいるジョブ、見込み時刻、ブロック選択
  scope.rs           新規: 枠の構成、枠ごとの計画、待ち理由
crates/qjob-db/
  migrations/0002_reservations.sql   新規
  src/reservations.rs                新規: 予約とメンバーの読み書き
  src/resources.rs  src/jobs.rs      変更: 新しい列
crates/qjob-api/src/
  reservation.rs     新規: 要求と応答の型、検査
  job.rs  resource.rs                変更: 追加フィールド
crates/qjob-daemon/src/
  reservations.rs    新規: 行ロックの下での作成・変更・期限切れ・有効化、応答の組み立て
  routes/reservations.rs             新規: 5 つのエンドポイント
  engine/tick.rs  routes/jobs.rs  routes/resources.rs   変更
crates/qjob-client/src/lib.rs        変更: 予約のメソッド
crates/qjob-cli/src/
  cmd/reservation.rs 新規: qjob reservation の各コマンド
  timearg.rs         新規: 時刻と期間の引数(status.rs から移す)
  cli.rs  table.rs  cmd/{status,submit,resources}.rs  cmd/admin/resources.rs  dashboard/{mod,view}.rs   変更
```

`.sqlx/`、README(英日)、`docs/smoke-test`(英日)、`skills/qjob/SKILL.md` も変わる。

---

### Task 1: 資源の枠を CPU 番号の集合に一般化する

**Files:**
- Modify: `crates/qjob-core/src/schedule.rs`、`crates/qjob-core/src/topology.rs`
- Modify(呼び出し側): `crates/qjob-daemon/src/engine/tick.rs`、`Limits` / `PlanInput` を組み立てている残りの箇所(`grep -rn 'Limits {\|PlanInput {' crates`)
- Test: 同じファイルの `mod tests`

**Interfaces:**
- Produces:
  - `pub struct Limits { pub cpu_ids: BTreeSet<u32>, pub gpu_ids: Vec<u32>, pub total_mem_mb: u32, pub max_walltime_sec: Option<u32> }`
  - `impl Limits { pub fn node(total_cpus: u32, gpu_ids: Vec<u32>, total_mem_mb: u32, max_walltime_sec: Option<u32>) -> Self }`(CPU は `0..total_cpus`)
  - `PlanInput` の `max_workers: usize` を `slots: usize`(この計画が起動してよいジョブ数)に置き換える。`plan()` は `running.len()` を引かない。
  - `impl Topology { pub fn restricted(&self, cpus: &BTreeSet<u32>, gpus: &BTreeSet<u32>) -> Topology }`: ノードは残し、コアは列挙された CPU だけに絞り(空になったコアは落とす)、GPU と `floating_gpus` も列挙されたものだけにする。
  - `reservation_window` を `backfill_window` に改名する(テストのモジュール名も)。

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[test]
fn plan_uses_only_the_cpu_ids_of_the_limits() {
    let limits = Limits { cpu_ids: (24..48).collect(), gpu_ids: vec![2, 3], total_mem_mb: 8192, max_walltime_sec: None };
    let topology = Topology::flat(48, &[0, 1, 2, 3]).restricted(&limits.cpu_ids, &[2, 3].into());
    let queued = [queued_job("aaaaaaaaaaaa", 2, 1, 1024)];
    let plan = plan(&input(&limits, &topology, &[], &queued));
    assert_eq!(plan.starts, vec![start("aaaaaaaaaaaa", &[24, 25], &[2])]);
}

#[test]
fn empty_limits_start_nothing_and_report_the_job() {
    let limits = Limits { cpu_ids: BTreeSet::new(), gpu_ids: vec![], total_mem_mb: 0, max_walltime_sec: None };
    let topology = Topology::flat(4, &[0]).restricted(&BTreeSet::new(), &BTreeSet::new());
    let queued = [queued_job("aaaaaaaaaaaa", 1, 0, 1)];
    let plan = plan(&input(&limits, &topology, &[], &queued));
    assert!(plan.starts.is_empty());
    assert_eq!(plan.unsatisfiable, vec![id("aaaaaaaaaaaa")]);
}

#[test]
fn slots_cap_the_starts_without_counting_running_jobs() {
    // running が 3 件あっても、slots = 1 なら 1 件起動する。
}
```

`topology.rs` には `restricted_keeps_only_listed_ids`(2 ノードのトポロジから CPU と GPU を絞り、ノード数は変わらず中身だけ減ること、コアのスレッドが片方だけ残る場合を含む)を足す。

- [ ] **Step 2: 失敗を確かめる** — Run: `cargo test -p qjob-core`。Expected: コンパイルエラー(`cpu_ids` がない)。
- [ ] **Step 3: 実装する。** 既存のテストは、`limits()` などの組み立て関数だけを直し、期待値には触れない。`tick.rs` は `Limits::node(...)` と `slots: max_workers.saturating_sub(running.len())` で今と同じ動きにする。
- [ ] **Step 4: 通ることを確かめる** — Run: `scripts/check.sh`。Expected: すべて成功。既存テストの期待値の差分がないこと(`git diff --stat` でスナップショットが変わっていない)。
- [ ] **Step 5: コミット** — `Generalize the scheduling limits to a set of CPU IDs`

---

### Task 2: CPU 区画と CPU 番号の決定(設計書 §6.3、§6.4)

**Files:**
- Create: `crates/qjob-core/src/reservation.rs`(`lib.rs` に `pub mod reservation;`)
- Test: 同じファイルの `mod tests`

**Interfaces:**
- Consumes: `Topology`(ノードの `cores`、`gpus`、`distance`)。渡すのは管理対象のトポロジ(`Topology::managed` の結果)。
- Produces:
  - `pub fn partition(topo: &Topology, gpu: u32) -> Vec<u32>`: その GPU の区画の CPU(昇順)。所属ノードのない GPU は空。
  - `pub fn default_cpus(topo: &Topology, gpus: &[u32]) -> u32`: 区画の CPU 数の合計。所属ノードのない GPU は「トポロジの CPU 数 ÷ GPU 数」。合計が 0 なら 1。
  - `pub fn default_mem_mb(total_mem_mb: u32, gpus: usize, managed_gpus: usize) -> u32`: `⌊total × gpus ÷ managed⌋`。
  - `pub struct Taken<'a> { pub cpus: &'a BTreeSet<u32>, pub gpus: &'a BTreeSet<u32> }`(他の予約が持つ番号)
  - `pub fn choose_cpus(topo: &Topology, gpus: &[u32], count: u32, taken: Taken<'_>) -> Option<Vec<u32>>`: §6.3 の規則で `count` 個(昇順)。足りなければ `None`。

区画は、ノードの物理コア `C` 個を管理対象 GPU `G` 枚で等分し、`i` 番目の GPU がコア `⌊i·C/G⌋..⌊(i+1)·C/G⌋` の全スレッドを持つ。

`choose_cpus` の順序:

1. 自分の区画のうち `taken.cpus` にないもの。足りるなら、予約の GPU があるノードに GPU の枚数比で配分し、各ノードで区画の物理コアを昇順に、コア単位で取る。
2. 足りなければ自分の区画の取れる分をすべて取り、同じノードの `taken.gpus` の GPU の区画の残りを ID の昇順で。
3. 同じノードの、`taken.gpus` にも自分にもない GPU の区画を ID の降順で。
4. 距離の近いノードの順に、2、3 と同じ取り方で。GPU のないノードの CPU は、そのノードの番で ID の昇順。

- [ ] **Step 1: 失敗するテストを書く。** トポロジは 2 種類用意する。`two_nodes()`: ノード 0 に CPU 0-47 と GPU 0-3、ノード 1 に CPU 48-95 と GPU 4-7。`lab()`: 1 ノード、CPU 0-31、GPU 0-3。

```rust
#[rstest]
#[case(0, 0..12)]
#[case(1, 12..24)]
#[case(4, 48..60)]
fn partition_splits_a_node_evenly(#[case] gpu: u32, #[case] cpus: Range<u32>) {
    assert_eq!(partition(&two_nodes(), gpu), cpus.collect::<Vec<_>>());
}

#[test]
fn defaults_follow_the_gpu_share() {
    assert_eq!(default_cpus(&two_nodes(), &[0, 1]), 24);
    assert_eq!(default_mem_mb(1_000_000, 2, 8), 250_000);
    assert_eq!(choose_cpus(&two_nodes(), &[0, 1], 24, none()), Some((0..24).collect()));
}

#[test]
fn fewer_cpus_come_from_the_start_of_the_partitions() {
    assert_eq!(choose_cpus(&two_nodes(), &[0, 1], 12, none()), Some((0..12).collect()));
}

#[test]
fn a_block_across_nodes_shares_by_gpu_count() {
    let cpus: Vec<u32> = (36..42).chain(48..54).collect();
    assert_eq!(choose_cpus(&two_nodes(), &[3, 4], 12, none()), Some(cpus));
}

#[test]
fn extra_cpus_come_from_the_highest_unreserved_partition() {
    // 設計書のレビューで出た例: GPU 3 に 16 個。GPU 0 の区画(0-7)には手を付けない。
    assert_eq!(choose_cpus(&lab(), &[3], 16, none()), Some((16..32).collect()));
}

#[test]
fn a_taken_partition_is_made_up_from_a_reserved_gpus_leftover() {
    let (cpus, gpus) = ((0..8).collect(), [3].into());
    let taken = Taken { cpus: &cpus, gpus: &gpus };
    assert_eq!(default_cpus(&lab(), &[0]), 8);
    assert_eq!(choose_cpus(&lab(), &[0], 8, taken), Some((24..32).collect()));
}

#[test]
fn too_few_unreserved_cpus_is_none() {
    let (cpus, gpus) = ((0..30).collect(), [1, 2, 3].into());
    assert_eq!(choose_cpus(&lab(), &[0], 8, Taken { cpus: &cpus, gpus: &gpus }), None);
}
```

加えて: SMT(8 物理コア × 2 スレッド、GPU 2 枚で `partition(0)` が `[0,1,2,3,16,17,18,19]`)、遠いノードからの補充(`two_nodes()` で GPU 0 に 60 個 → ノード 0 の 48 個とノード 1 の 12 個)、所属ノードのない GPU の `default_cpus`、コア数が GPU 数より少ないノードで `default_cpus` が 1 以上になること。proptest で「返る番号は `count` 個で重複がなく、`taken.cpus` と交わらない」を確かめる。

- [ ] **Step 2: 失敗を確かめる** — Run: `cargo test -p qjob-core reservation`。Expected: コンパイルエラー。
- [ ] **Step 3: 実装する。** 配分の端数と、SMT のコアを途中まで取る場合は、`placement.rs` の `share_by_window` / `pick_cpus` と同じ扱いにする(使える関数は `pub(crate)` にして使い回す)。
- [ ] **Step 4: 通ることを確かめる** — Run: `scripts/check.sh`
- [ ] **Step 5: コミット** — `Add CPU partitions and CPU selection for reservations`

---

### Task 3: 塞いでいるジョブ、見込み時刻、ブロックの選択(設計書 §6.2、§6.4、§6.5、§6.3)

**Files:**
- Modify: `crates/qjob-core/src/reservation.rs`
- Test: 同じファイルの `mod tests`

**Interfaces:**
- Consumes: Task 2 の `choose_cpus`、`default_cpus`、`Taken`。`schedule::RunningJob`。
- Produces:

```rust
/// 予約 1 つ。スライスは作成の古い順に並べる。
pub struct Reservation {
    pub id: i64,
    pub gpus: BTreeSet<u32>,
    pub cpus: BTreeSet<u32>,
    pub mem_mb: u32,
    pub members: BTreeSet<String>,
    pub active: bool,
}
/// 資源を持っているジョブ(running / cancelling)。
pub struct Holder {
    pub job: RunningJob,
    pub user: String,
    /// 起動した予約。共有分なら None。
    pub started_by: Option<i64>,
}
impl Holder { pub fn ends_by(&self, now: Timestamp) -> Option<Timestamp> } // cancelling は now、walltime なしは None
pub struct Blocker { pub job: JobId, pub user: String, pub gpus: Vec<u32>, pub cpus: Vec<u32>, pub ends_by: Option<Timestamp> }
pub enum ReadyBy { Now, At(Timestamp), Unknown }
pub struct Readiness { pub blockers: Vec<Blocker>, pub mem_shortfall_mb: u32, pub ready_by: ReadyBy }
impl Readiness { pub fn is_ready(&self) -> bool } // blockers が空で shortfall が 0
pub fn readiness(total_mem_mb: u32, all: &[Reservation], index: usize, holders: &[Holder], now: Timestamp) -> Readiness;
pub struct Block { pub gpus: Vec<u32>, pub cpus: Vec<u32> }
pub fn choose_block(topo: &Topology, count: u32, cpus: Option<u32>, all: &[Reservation], holders: &[Holder], now: Timestamp) -> Option<Block>;
```

- 塞いでいるジョブ: `all[index]` の番号を 1 つでも持つ `Holder` のうち、`user` がメンバーでなく、`started_by` が `all[index].id` でもないもの。`Blocker` の `gpus` / `cpus` は重なっている番号だけ。
- メモリ条件: `started_by` が `None` の `Holder` のメモリの合計 ≤ `total_mem_mb` −(`active` な予約のメモリの合計)−(`all[..=index]` のうち `active` でない予約のメモリの合計)。足りない分が `mem_shortfall_mb`。
- `ready_by`: 塞いでいるジョブの `ends_by` の最大と、メモリ条件が成り立つ時刻(共有分の `Holder` を `ends_by` の早い順に終わらせて求める)の、遅いほう。どちらにも待つものがなければ `Now`。`ends_by` が `None` のジョブを待つ必要があれば `Unknown`。
- `choose_block`: 予約されていない管理対象 GPU の連続区間から長さ `count` の窓を列挙する。窓ごとに CPU(`cpus` が `None` なら `default_cpus`)を `choose_cpus` で求め、取れない窓は捨てる。残りを(塞いでいるジョブだけで決めた `ReadyBy`: `Now` < `At(早い)` < `At(遅い)` < `Unknown`、またがるノード数、区間の長さ、区間の内側か、先頭 ID)の昇順で比べ、最小のものを返す。

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[test]
fn a_foreign_job_blocks_until_its_walltime() {
    // 設計書 付録 A の 3: suzuki のジョブが GPU 1 と CPU 0-7 を持つ。
    let all = [reservation(1, &[0, 1], 0..24, 250_000, &["araka", "sato"], false)];
    let holders = [holder("3f2a91c0d4e7", "suzuki", 0..8, &[1], 16_000, Some(hours(14)), None)];
    let r = readiness(1_000_000, &all, 0, &holders, now());
    assert_eq!(r.blockers, vec![Blocker { job: id("3f2a91c0d4e7"), user: "suzuki".into(), gpus: vec![1], cpus: (0..8).collect(), ends_by: Some(now() + hours(14)) }]);
    assert_eq!(r.ready_by, ReadyBy::At(now() + hours(14)));
    assert!(!r.is_ready());
}

#[rstest]
#[case::member("sato", None)]            // メンバーのジョブ
#[case::own("tanaka", Some(1))]          // 外れたメンバーの、この予約が起動したジョブ
fn these_jobs_do_not_block(#[case] user: &str, #[case] started_by: Option<i64>) { /* is_ready() */ }

#[test]
fn a_job_without_walltime_makes_the_time_unknown() { /* ready_by == Unknown */ }

#[test]
fn a_cancelling_job_is_expected_to_end_now() { /* blockers[0].ends_by == Some(now), ready_by == At(now) */ }

#[test]
fn memory_waits_for_shared_jobs_in_creation_order() {
    // total 1000。共有分のジョブが 600 を使用(walltime あり)。予約 A(400、先)と B(300、後)はともに pending。
    // A: 600 <= 1000 - 400 → 不足 0。B: 600 <= 1000 - 400 - 300 が偽 → 不足 300、ready_by はそのジョブの終了時刻。
}

#[test]
fn the_block_at_the_end_of_the_free_run_wins() {
    // 設計書 付録 A の 2: two_nodes()、suzuki のジョブが GPU 1 を持つ。--gpus 2 → GPU 6,7 と CPU 72-95。
    let block = choose_block(&two_nodes(), 2, None, &[], &[suzuki_on_gpu_1()], now()).unwrap();
    assert_eq!((block.gpus, block.cpus), (vec![6, 7], (72..96).collect()));
}

#[test]
fn a_busy_block_is_chosen_only_when_nothing_is_free() { /* 全窓が塞がれているとき、最も早く空く窓 */ }

#[test]
fn reserved_gpus_are_not_candidates() { /* all に GPU 4-7 の予約 → 窓は 0-3 の中だけ。なければ None */ }
```

- [ ] **Step 2: 失敗を確かめる** — Run: `cargo test -p qjob-core reservation`
- [ ] **Step 3: 実装する**
- [ ] **Step 4: 通ることを確かめる** — Run: `scripts/check.sh`
- [ ] **Step 5: コミット** — `Add readiness and block selection for reservations`

---

### Task 4: 枠の構成と枠ごとの計画(設計書 §6.7、§7)

**Files:**
- Create: `crates/qjob-core/src/scope.rs`(`lib.rs` に `pub mod scope;`)
- Test: 同じファイルの `mod tests`

**Interfaces:**
- Consumes: Task 1 の `Limits`、`PlanInput { slots, .. }`、`plan`、`Topology::restricted`。Task 3 の `Reservation`、`Holder`。
- Produces:

```rust
pub struct Waiting { pub job: QueuedJob, pub user: String }
pub struct ScopesInput<'a> {
    pub now: Timestamp,
    pub node: &'a Limits,            // ノード全体
    pub topology: &'a Topology,      // 管理対象のトポロジ
    pub reservations: &'a [Reservation],  // 作成の古い順。active は判定済み
    pub holders: &'a [Holder],
    pub queued: &'a [Waiting],
    pub max_workers: usize,
    pub aging_factor: f64,
}
pub struct ScopedStart { pub start: Start, pub reservation: Option<i64> }
pub struct ScopedPlan { pub starts: Vec<ScopedStart>, pub unsatisfiable: Vec<JobId> }
pub fn shared_limits(node: &Limits, reservations: &[Reservation]) -> Limits;
pub fn reservation_limits(node: &Limits, reservation: &Reservation) -> Limits; // max_walltime_sec は node のもの
pub fn plan_scopes(input: &ScopesInput<'_>) -> ScopedPlan;
pub enum WaitReason { ReservationPending, ExceedsReservation, ExceedsShared }
pub fn wait_reason(job: &QueuedJob, user: &str, node: &Limits, reservations: &[Reservation]) -> Option<WaitReason>;
```

- `shared_limits`: CPU / GPU は `node` からすべての予約(待機中を含む)の番号を引いたもの。メモリは `node.total_mem_mb` − 予約のメモリの合計(下限 0)。
- `plan_scopes`: 有効な予約を順に、最後に共有分を計画する。待機ジョブは、`user` がメンバーである予約があればその予約へ(待機中の予約なら、どの枠にも入れない)、なければ共有分へ。枠に渡す実行中ジョブは、`started_by` がその枠のものはそのまま、それ以外はメモリを 0 にして渡す。残りの起動数は `max_workers − holders.len()` から始め、枠が起動した分だけ減らす。
- 予約の番号がトポロジにないときは、`Topology::restricted` の結果に現れないだけで、パニックしない。`Limits.cpu_ids` も、トポロジにある番号だけにする。

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[test]
fn without_reservations_the_result_equals_plan() {
    // proptest: ランダムな running / queued で、plan_scopes の starts が plan() の starts と一致し、reservation がすべて None。
}

#[test]
fn members_start_inside_and_others_outside() {
    // lab()(CPU 32、GPU 0-3)。予約 1: GPU 2,3、CPU 16-31、active、メンバー araka。
    // araka と suzuki が GPU 1 枚・CPU 4 個のジョブを 1 つずつ投入。
    // araka → GPU 2 か 3、CPU は 16-31 の中、reservation == Some(1)。suzuki → GPU 0 か 1、CPU は 0-15 の中、None。
}

#[test]
fn a_blocked_head_in_one_scope_does_not_stall_another() {
    // 予約の中で GPU 2 枚のジョブが詰まっている(GPU 2 が使用中)。共有分の suzuki のジョブは起動する。逆向きも確かめる。
}

#[test]
fn members_of_a_pending_reservation_wait() {
    // 予約が active == false。メンバーのジョブは共有分が空いていても起動しない。unsatisfiable にも入らない。
}

#[test]
fn pending_reservations_shrink_the_shared_pool() {
    // 待機中の予約の GPU には、メンバーでないユーザーのジョブも入らない。
}

#[test]
fn a_members_job_too_large_for_the_reservation_does_not_stall_it() {
    // Review Focus 1: GPU 2 枚の予約に GPU 3 枚のジョブ(先に投入)と GPU 1 枚のジョブ。後者は起動し、前者は unsatisfiable に入る。
}

#[test]
fn an_empty_shared_pool_starts_nothing_and_does_not_panic() {
    // Review Focus 2: 全 GPU・全 CPU・全メモリを予約。suzuki の CPU 1 個のジョブは起動せず、unsatisfiable に入る。
}

#[test]
fn reservation_ids_missing_from_the_topology_are_ignored() {
    // Review Focus 5: 予約の CPU が 16-39、トポロジは 0-31。メンバーのジョブは 16-31 の中だけで起動する。
}

#[test]
fn max_workers_bounds_the_total_across_scopes() {
    // holders 2 件、max_workers 3。2 つの枠に起動できるジョブが 1 つずつあっても、起動は合計 1 件。予約の枠が先。
}

#[test]
fn memory_counts_in_the_scope_that_started_the_job() {
    // 予約(mem 8192)の番号を持つが started_by == None のメンバーのジョブ(mem 8192)。
    // 予約の中の別のジョブ(mem 4096)は、メモリが理由で止められない。
}

#[rstest]
#[case::pending(/* メンバー、予約が pending */, Some(WaitReason::ReservationPending))]
#[case::too_big_inside(/* メンバー、GPU 3 枚を GPU 2 枚の予約に */, Some(WaitReason::ExceedsReservation))]
#[case::too_big_outside(/* メンバーでない、GPU 3 枚、共有分は GPU 2 枚 */, Some(WaitReason::ExceedsShared))]
#[case::ordinary(/* メンバーでない、GPU 1 枚 */, None)]
fn wait_reasons(#[case] ..., #[case] expected: Option<WaitReason>) {}
```

proptest でもう 1 つ: 予約がランダムにあるとき、枠同士の CPU / GPU 番号は交わらず、合わせると `node` に一致する。どの `ScopedStart` の番号も、自分の枠の中にある。

- [ ] **Step 2: 失敗を確かめる** — Run: `cargo test -p qjob-core scope`
- [ ] **Step 3: 実装する**
- [ ] **Step 4: 通ることを確かめる** — Run: `scripts/check.sh`
- [ ] **Step 5: コミット** — `Plan each reservation and the shared pool as its own scope`

---

### Task 5: データベース(設計書 §8)

**Files:**
- Create: `crates/qjob-db/migrations/0002_reservations.sql`、`crates/qjob-db/src/reservations.rs`
- Modify: `crates/qjob-db/src/lib.rs`、`resources.rs`、`jobs.rs`、`convert.rs`(必要なら)、`.sqlx/`
- Modify(呼び出し側): `mark_running` と `ResourceRow` / `JobRow` を組み立てている箇所(テストを含む)
- Test: `crates/qjob-db/tests/queries.rs`、`crates/qjob-db/tests/schema.rs`

**Interfaces:**
- Consumes: なし。
- Produces(`qjob-core/src/reservation.rs` に足す): `pub enum ReservationMode { Admin, SelfService }`。文字列は `admin` / `self`。`as_str` と `FromStr` を `JobStatus` と同じ形で持つ。
- Produces(`qjob-db`):

```rust
pub struct ReservationRow {
    pub id: i64, pub name: String, pub owner: String,
    pub members: Vec<String>,           // 昇順
    pub gpu_ids: Vec<u32>, pub cpu_ids: Vec<u32>,   // 昇順
    pub mem_mb: u32, pub active: bool,
    pub duration_sec: Option<u32>, pub expires_at: Option<Timestamp>,
    pub created_at: Timestamp, pub activated_at: Option<Timestamp>,
}
pub struct NewReservation { /* id、created_at、activated_at 以外の ReservationRow の項目 */ }
pub async fn list_reservations<'e>(ex: impl PgExecutor<'e>) -> Result<Vec<ReservationRow>, DbError>; // created_at, id の昇順
pub async fn insert_reservation(tx: &mut Transaction<'_, Postgres>, new: &NewReservation, now: Timestamp) -> Result<ReservationRow, DbError>;
pub async fn update_reservation(tx: &mut Transaction<'_, Postgres>, row: &ReservationRow) -> Result<(), DbError>; // name、owner、created_at 以外を書き、メンバーを置き換える
pub async fn delete_reservation(tx: &mut Transaction<'_, Postgres>, id: i64) -> Result<bool, DbError>;
```

  - `ResourceRow` に `reservation_mode: ReservationMode`、`reservation_max_gpus: Option<u32>`、`reservation_max_sec: Option<u32>`。`update_resources` はこれらも書く。
  - `JobRow` に `reservation_id: Option<i64>`。
  - `mark_running(tx, id, cpus, gpus, now, reservation_id: Option<i64>)`。
  - `insert_reservation` は、`active` なら `activated_at = now` とする。

- [ ] **Step 1: マイグレーションを書く。** 中身は設計書 §8 の SQL のとおり(列名、CHECK 制約、`ON DELETE CASCADE` / `ON DELETE SET NULL` を変えない)。
- [ ] **Step 2: 失敗するテストを書く**(`#[sqlx::test]`)

```rust
async fn a_reservation_round_trips_with_its_members(pool: PgPool)        // insert → list で全項目が一致、members は昇順
async fn a_user_cannot_be_in_two_reservations(pool: PgPool)              // 2 つ目の insert が Err(主キー違反)
async fn deleting_a_reservation_frees_its_members_and_jobs(pool: PgPool) // members の行が消え、jobs.reservation_id が NULL になる
async fn update_replaces_members_and_resources(pool: PgPool)
async fn mark_running_records_the_reservation(pool: PgPool)
async fn resources_default_to_admin_mode_without_limits(pool: PgPool)    // reservation_mode == Admin、上限は None
async fn a_reservation_needs_a_gpu(pool: PgPool)                         // gpu_ids が空の insert が Err(CHECK)
```

`schema.rs` の「新規 DB への適用と再実行」のテストが `0002` を含めて通ること。

- [ ] **Step 3: 失敗を確かめる** — Run: `DATABASE_URL=$(scripts/dev-db.sh url) cargo test -p qjob-db`
- [ ] **Step 4: 実装し、`.sqlx/` を作り直す** — Run: `scripts/sqlx-prepare.sh`
- [ ] **Step 5: 通ることを確かめる** — Run: `scripts/check.sh`
- [ ] **Step 6: コミット** — `Add the reservation tables and queries`

---

### Task 6: API の型(設計書 §9)

**Files:**
- Create: `crates/qjob-api/src/reservation.rs`(`lib.rs` に足す)
- Modify: `crates/qjob-api/src/job.rs`、`resource.rs`、`tests.rs`、`src/snapshots/`
- Test: `crates/qjob-api/src/tests.rs`

**Interfaces:**
- Produces(すべて `Serialize` / `Deserialize` / `ToSchema`):

```rust
pub enum ReservationStatus { Pending, Active }                    // "pending" / "active"
pub enum ReservationMode { Admin, SelfService }                   // "admin" / "self"。core の型との相互変換を付ける
pub enum WaitReason { ReservationPending, ExceedsReservation, ExceedsShared } // snake_case
pub struct BlockerResponse { pub job_id: String, pub user: String, pub gpus: Vec<u32>, pub cpus: Vec<u32>, pub ends_by: Option<Timestamp> }
pub struct ReservationResponse {
    pub name: String, pub owner: String, pub members: Vec<String>,
    pub gpu_ids: Vec<u32>, pub cpu_ids: Vec<u32>, pub mem_mb: u32,
    pub status: ReservationStatus,
    pub created_at: Timestamp, pub activated_at: Option<Timestamp>,
    pub expires_at: Option<Timestamp>, pub duration_sec: Option<u32>,
    pub used_gpus: u32, pub used_cpus: u32, pub used_mem_mb: u32, pub free_gpu_ids: Vec<u32>,
    pub blockers: Vec<BlockerResponse>, pub mem_shortfall_mb: u32,
    pub ready_by: Option<Timestamp>,   // pending で null なら「見込みなし」
}
pub struct ReservationListResponse { pub reservations: Vec<ReservationResponse>, pub mode: ReservationMode, pub max_gpus: Option<u32>, pub max_sec: Option<u32> }
pub struct ReservationCreateRequest {
    pub name: Option<String>, pub owner: Option<String>, pub members: Vec<String>,
    pub gpu_ids: Option<Vec<u32>>, pub gpus: Option<u32>,
    pub cpus: Option<u32>, pub mem_mb: Option<u32>,
    pub until: Option<Timestamp>, pub for_sec: Option<u32>, pub forever: bool,
}
pub struct ReservationUpdateRequest {
    pub gpu_ids: Option<Vec<u32>>, pub cpus: Option<u32>, pub mem_mb: Option<u32>,
    pub until: Option<Timestamp>, pub for_sec: Option<u32>, pub forever: bool,
    pub add_members: Vec<String>, pub remove_members: Vec<String>,
}
impl ReservationCreateRequest { pub fn validate(&self) -> Result<(), String> }
impl ReservationUpdateRequest { pub fn validate(&self) -> Result<(), String> }
pub struct SharedPoolResponse { pub cpus: u32, pub gpu_ids: Vec<u32>, pub mem_mb: u32, pub used_cpus: u32, pub used_gpus: u32, pub used_mem_mb: u32, pub free_gpu_ids: Vec<u32>, pub max_contiguous_free_gpus: u32 }
```

  - `JobResponse` に `reservation: Option<String>`、`wait_reason: Option<WaitReason>`。
  - `ResourceResponse` に `reservation_mode: ReservationMode`(既定 `Admin`)、`reservation_max_gpus: Option<u32>`、`reservation_max_sec: Option<u32>`、`shared: Option<SharedPoolResponse>`。
  - `ResourceUpdateRequest` に `reservation_mode: Option<ReservationMode>`、`reservation_max_gpus: Option<u32>`、`reservation_max_sec: Option<u32>`。後の 2 つは **0 で上限なしに戻す**。`validate` の「1 つは指定する」の判定に含める。
- 検査の規則: 作成は `gpu_ids` と `gpus` のちょうど一方(空のリスト、0、重複は不可)、`until` / `for_sec` / `forever` のちょうど 1 つ、`cpus` / `mem_mb` / `for_sec` は 1 以上。変更は期限の指定が高々 1 つで、何か 1 項目は指定されていること。上限は `resource.rs` の `MAX_CPUS` / `MAX_GPUS` / `DB_INT_MAX` に揃える。

- [ ] **Step 1: 失敗するテストを書く。** `validate` の各規則を rstest で(通る例と、落ちる例ごとのメッセージ)。JSON の形は insta のスナップショットで: 待機中の予約 1 件(blockers あり)、`reservation` と `wait_reason` の入った `JobResponse`(既存のスナップショットを更新)。古いサーバーの応答(新しいフィールドなし)を `JobResponse` と `ResourceResponse` に読ませて既定値になること。
- [ ] **Step 2: 失敗を確かめる** — Run: `cargo test -p qjob-api`
- [ ] **Step 3: 実装する**
- [ ] **Step 4: 通ることを確かめる** — Run: `scripts/check.sh`(スナップショットは `cargo insta review` で確かめて受け入れる)
- [ ] **Step 5: コミット** — `Add the reservation API types`

---

### Task 7: スケジューリングの処理に枠を入れる(設計書 §6.2、§7.2)

**Files:**
- Create: `crates/qjob-daemon/src/reservations.rs`(`lib.rs` に足す)
- Modify: `crates/qjob-daemon/src/engine/tick.rs`
- Test: `crates/qjob-daemon/tests/tick.rs`、`crates/qjob-daemon/tests/common/engine_setup.rs`(予約を作る補助)

**Interfaces:**
- Consumes: Task 3、4 の core の関数。Task 5 の DB の関数。
- Produces(`crates/qjob-daemon/src/reservations.rs`):

```rust
pub(crate) fn node_limits(resources: &ResourceRow) -> Limits;
pub(crate) fn core_reservations(rows: &[ReservationRow]) -> Vec<Reservation>;
pub(crate) fn holders(active: &[JobRow]) -> Vec<Holder>;
/// 期限の過ぎた予約を消し、条件の成り立つ待機中の予約を有効にする。残った行を返す。
pub(crate) async fn settle(
    tx: &mut Transaction<'_, Postgres>,
    resources: &ResourceRow,
    active: &[JobRow],
    now: Timestamp,
) -> Result<Vec<ReservationRow>, DbError>;
```

  - `settle`: `expires_at <= now` の行を消す。待機中の行を作成の古い順に見て、`readiness(..).is_ready()` なら `active = true`、`activated_at = now` とし、`duration_sec` があれば `expires_at = now + duration_sec`、`duration_sec = None` として書く。先に有効にした予約は、後の予約のメモリ条件では有効なものとして数える。消したとき・有効にしたときに `tracing::info!` で 1 行ずつ出す(予約の名前、持ち主、理由)。
- `mark_planned` の流れ: 資源、実行中、待機を読む → `settle` → `plan_scopes` → 各 `ScopedStart` を `mark_running(.., reservation)` で記録する。`warn_unsatisfiable` は今の文言のまま使い、予約があるときは「いまの枠に収まらない」ことが分かる一文を足す。警告を 1 回にする単位には、予約の構成の変化(行の `id` と `active` の組)も含める。

- [ ] **Step 1: 失敗するテストを書く**(`#[sqlx::test]`、既存の `engine_setup` の流儀で。資源は CPU 8・GPU 0-3・メモリ 8192 など小さく設定する)

```rust
async fn a_member_job_runs_only_on_the_reserved_ids(pool: PgPool)
    // 予約: GPU 2,3、CPU 4-7、active、メンバー = current_user()。投入 → assigned_gpus ⊆ {2,3}、assigned_cpus ⊆ {4..8}、reservation_id == 予約の id
async fn another_users_job_stays_out_of_the_reservation(pool: PgPool)
    // 共有分(GPU 0,1)が埋まっていて予約の GPU が空いていても、メンバーでないユーザーのジョブは queued のまま
async fn a_pending_reservation_activates_when_the_blocker_ends(pool: PgPool)
    // 他人の running のジョブが GPU 2 を持つ → tick 後も pending、メンバーのジョブは queued。
    // ジョブを終わらせて tick → active、activated_at が入り、メンバーのジョブが起動する
async fn a_for_reservation_gets_its_deadline_on_activation(pool: PgPool)
    // duration_sec = 3600、expires_at = None で作る → 有効化後、expires_at == activated_at + 3600 秒、duration_sec == None
async fn an_expired_reservation_releases_its_queue_and_keeps_its_jobs(pool: PgPool)
    // expires_at を過去にする → tick 後、行がなく、動いていたジョブは running のまま reservation_id が NULL、待機ジョブは共有分で起動する
async fn a_pending_reservation_past_its_deadline_is_removed_not_activated(pool: PgPool)   // Review Focus 4
async fn an_oversized_member_job_is_skipped_and_starts_after_release(pool: PgPool)        // Review Focus 1
```

既存の `tick.rs` のテストは、期待値を変えずに通ること。

- [ ] **Step 2: 失敗を確かめる** — Run: `DATABASE_URL=$(scripts/dev-db.sh url) cargo test -p qjob-daemon --test tick`
- [ ] **Step 3: 実装する**
- [ ] **Step 4: 通ることを確かめる** — Run: `scripts/check.sh`
- [ ] **Step 5: コミット** — `Schedule reservations and the shared pool in each pass`

---

### Task 8: 予約のエンドポイント(設計書 §6.3〜§6.9、§9)

**Files:**
- Create: `crates/qjob-daemon/src/routes/reservations.rs`
- Modify: `crates/qjob-daemon/src/routes/mod.rs`(ルートの登録)、`crates/qjob-daemon/src/reservations.rs`
- Test: `crates/qjob-daemon/tests/api_reservations.rs`(新規)

**Interfaces:**
- Consumes: Task 2、3 の core の関数、Task 5 の DB、Task 6 の型、Task 7 の `settle` など。`CurrentUser { name, admin }`、`AppState`、`ApiError`、`state.engine.wake()`。
- Produces:
  - `GET /reservations` → `ReservationListResponse`、`GET /reservations/{name}` → `ReservationResponse`
  - `POST /reservations` → 201 と `ReservationResponse`、`PATCH /reservations/{name}` → 200、`DELETE /reservations/{name}` → 204
  - `pub(crate) fn reservation_response(row: &ReservationRow, index: usize, all: &[ReservationRow], resources: &ResourceRow, active: &[JobRow], now: Timestamp) -> ReservationResponse`(`reservations.rs` に置く。Task 9 も使う)

作成の手順(1 つのトランザクション、最初に `lock_resources`):

1. `validate()`。権限(§6.8 の表)。`owner` の指定と `forever` は管理者だけ。持ち主は必ずメンバーに入れる。名前の既定は持ち主のユーザー名。
2. メンバーが OS ユーザーとして存在すること(`POST /auth/token` と同じ検査を使う)。どのメンバーも別の予約に入っていないこと。名前が重複していないこと。
3. 管理対象のトポロジ(`state.host.topology.managed(..)`)の上で GPU を決める。`gpu_ids` なら、管理対象であることと、他の予約と重ならないことを確かめる。`gpus` なら `choose_block`。
4. CPU を `choose_cpus`(個数は `cpus` か `default_cpus`)、メモリを `mem_mb` か `default_mem_mb` で決める。予約のメモリの合計が `total_mem_mb` を超えないこと。
5. 管理者でないユーザー: GPU の枚数 ≤ `reservation_max_gpus`、CPU ≤ `default_cpus`、メモリ ≤ `default_mem_mb`、期限 ≤ `reservation_max_sec`(`until` は `now + 上限` 以内、`for_sec` は上限以内)。
6. `until` は `now` より後であること。
7. 挿入し、`settle` を呼んで有効化を判定し、コミットして `wake()`。応答は判定後の状態。

変更の手順は §6.9 のとおり。CPU 番号を決め直すときは、この予約自身の番号を `Taken` に含めない。資源を変えたら、その行の `active` を `readiness(..).is_ready()` の結果で置き換える(有効な予約が `pending` に戻るのはここだけ)。有効な予約に `for_sec` を指定したら `expires_at = now + for_sec`、待機中で期限が未確定なら `duration_sec` を置き換える。メモリ量は、`reservation_id` がその予約である実行中ジョブの `req_mem_mb` の合計より小さくできない。自分だけを `remove_members` に入れた要求は「抜ける」として、`self` モードなら持ち主以外の本人に許す。解放は行を消して `wake()`。

作成・変更・解放のたびに、`tracing::info!` で 1 行出す(予約の名前、操作したユーザー、結果の状態)。

エラーの対応: 権限なし 403、予約なし 404、番号の重なり・メンバーの重複・名前の重複 409、値の誤りと上限超過 422。`detail` には、重なった予約の名前・持ち主・期限、または指定できる上限を入れる。

- [ ] **Step 1: 失敗するテストを書く**(`TestApp` と `issue_token` を使う。管理者は `QJOB_ADMIN_USERS` 相当の設定で用意する。既存の `api_resources.rs` の流儀に合わせる)

```rust
// 作成
async fn admin_creates_an_active_reservation_with_defaults(pool)   // CPU 32・GPU 0-3・mem 64000 で gpu_ids [2,3] → cpu_ids 16..32、mem_mb 32000、status active、201
async fn count_only_picks_a_free_block(pool)                        // gpus: 2 → gpu_ids が [2,3](区間の端、他人のジョブが GPU 0 にいる)
async fn a_busy_gpu_makes_it_pending_with_the_reason(pool)          // 他人の running が GPU 2 を持つ → status pending、blockers に job_id・user・gpus [2]、ready_by == started_at + walltime
async fn a_blocker_without_walltime_gives_no_ready_time(pool)       // ready_by == null
async fn overlapping_gpus_are_a_conflict(pool)                      // 409、detail に相手の名前と持ち主
async fn a_member_of_another_reservation_is_a_conflict(pool)        // 409
async fn an_unknown_os_user_is_refused(pool)                        // POST /auth/token が未知のユーザーに返すのと同じステータス
async fn a_past_deadline_is_refused(pool)                           // 422(Review Focus 4)
async fn memory_beyond_the_node_is_refused(pool)                    // 422、detail に指定できる上限
// 権限
async fn users_cannot_create_in_admin_mode(pool)                    // 403
async fn users_create_their_own_in_self_mode(pool)                  // 201、owner == 本人
async fn users_cannot_name_another_owner_or_forever(pool)           // 403
async fn self_mode_limits_bind_users_but_not_admins(pool)           // max_gpus 1 で gpus 2 → 422、max_sec 3600 で for_sec 7200 → 422、管理者は 201
async fn users_cannot_take_more_cpus_or_memory_than_the_share(pool) // cpus 既定+1 → 422、mem 既定+1 → 422、少ない指定は 201
async fn everyone_can_list_and_read(pool)                           // 200、mode と上限が載る
// 変更と解放
async fn the_owner_extends_the_deadline(pool)
async fn for_on_an_active_reservation_counts_from_now(pool)         // PATCH for_sec 3600 → expires_at が now + 3600 秒(±数秒)
async fn growing_onto_a_busy_gpu_returns_to_pending(pool)           // active → PATCH gpu_ids を他人のジョブがいる GPU まで広げる → pending、expires_at は変わらない
async fn changing_gpus_resets_cpus_and_memory_to_the_defaults(pool) // 2 枚(cpus 8 に絞った)→ 3 枚、cpus 省略 → 3 枚分の既定値
async fn memory_cannot_shrink_below_what_its_jobs_hold(pool)        // 409
async fn a_member_leaves_in_self_mode_but_the_owner_cannot(pool)    // 200 / 409
async fn only_the_owner_or_an_admin_changes_and_releases(pool)      // 他のメンバーは 403
async fn release_keeps_running_jobs_and_wakes_the_engine(pool)      // 204、ジョブは running のまま、reservation_id が NULL
async fn concurrent_overlapping_creates_yield_one_winner(pool)      // Review Focus 3: 同じ gpu_ids の POST を 2 つ並行に → 201 と 409 が 1 つずつ、行は 1 つ
```

OpenAPI の文書に 5 つの操作が載ること(既存の `/openapi.json` のテストに足す)。

- [ ] **Step 2: 失敗を確かめる** — Run: `DATABASE_URL=$(scripts/dev-db.sh url) cargo test -p qjob-daemon --test api_reservations`
- [ ] **Step 3: 実装する**
- [ ] **Step 4: 通ることを確かめる** — Run: `scripts/check.sh`
- [ ] **Step 5: コミット** — `Add the reservation endpoints`

---

### Task 9: ジョブと資源のエンドポイントへの反映(設計書 §6.7、§6.8、§6.10、§9)

**Files:**
- Modify: `crates/qjob-daemon/src/routes/jobs.rs`、`crates/qjob-daemon/src/routes/resources.rs`
- Test: `crates/qjob-daemon/tests/api_jobs.rs`、`crates/qjob-daemon/tests/api_resources.rs`

**Interfaces:**
- Consumes: Task 4 の `shared_limits`、`reservation_limits`、`wait_reason`。Task 6 の型。Task 7 の `node_limits`、`core_reservations`、`holders`。
- Produces: 追加フィールドの入った `JobResponse` / `ResourceResponse`。`PUT /resources` が 3 つの設定を受け付ける。

- `POST /jobs`: 投入者がメンバーなら、`fit_to_resources` の代わりに予約の大きさ(`reservation_limits`)で検査する。文言は既存のものに揃え、末尾に予約の名前を足す(例: `... (1–8) in reservation 'araka'.`)。walltime の扱いは今のまま。
- `GET /jobs`、`GET /jobs/{id}`: `reservation` は、待機中ならメンバーの表から、実行中なら `reservation_id` から引いた名前。`wait_reason` は待機中のジョブだけ。一覧では、予約と資源を要求につき 1 回だけ読む。
- `GET /resources`: `shared` と 3 つの設定を埋める。既存のフィールドはノード全体のまま。
- `PUT /resources`: 3 つの設定を書く。予約に入っている GPU / CPU を管理対象から外す変更と、`total_mem_mb` を予約の合計より小さくする変更は 409 とし、妨げている予約の名前を示す。

- [ ] **Step 1: 失敗するテストを書く**

```rust
// api_jobs.rs
async fn a_members_job_is_checked_against_the_reservation(pool)     // GPU 2 枚の予約に --gpus 3 → 422、detail に予約の名前。--gpus 2 → 201
async fn a_non_member_is_checked_against_the_node(pool)             // 共有分が GPU 2 枚でも、--gpus 4 は 201 で wait_reason == "exceeds_shared"
async fn queued_jobs_report_their_reservation_and_reason(pool)      // pending の予約のメンバー → reservation == 名前、wait_reason == "reservation_pending"
async fn a_job_queued_before_the_reservation_reports_exceeds_reservation(pool) // Review Focus 1
async fn running_jobs_report_the_reservation_that_started_them(pool)
// api_resources.rs
async fn the_shared_pool_excludes_reserved_ids_and_memory(pool)     // shared.gpu_ids、shared.cpus、shared.mem_mb、free_gpu_ids
async fn a_fully_reserved_node_reports_an_empty_shared_pool(pool)   // Review Focus 2: 200、shared.cpus == 0、gpu_ids が空
async fn admins_set_the_mode_and_the_limits(pool)                   // PUT → GET で反映。0 で上限が null に戻る
async fn removing_a_reserved_gpu_is_a_conflict(pool)                // 409、detail に予約の名前
async fn shrinking_cpus_or_memory_under_the_reservations_is_a_conflict(pool)
```

- [ ] **Step 2: 失敗を確かめる** — Run: `DATABASE_URL=$(scripts/dev-db.sh url) cargo test -p qjob-daemon --test api_jobs --test api_resources`
- [ ] **Step 3: 実装する**
- [ ] **Step 4: 通ることを確かめる** — Run: `scripts/check.sh`
- [ ] **Step 5: コミット** — `Report reservations on jobs and resources`

---

### Task 10: クライアントと `qjob reservation` コマンド(設計書 §6.6、§10)

**Files:**
- Create: `crates/qjob-cli/src/cmd/reservation.rs`、`crates/qjob-cli/src/timearg.rs`
- Modify: `crates/qjob-client/src/lib.rs`、`crates/qjob-cli/src/cli.rs`、`cmd/mod.rs`、`cmd/status.rs`(時刻の解釈を `timearg.rs` へ移す)、`cmd/admin/resources.rs`、`table.rs`、`main.rs`
- Test: `crates/qjob-client/tests/client.rs`、`crates/qjob-cli/tests/cli.rs`、`table.rs` と `timearg.rs` の `mod tests`

**Interfaces:**
- Consumes: Task 6 の型。
- Produces:
  - `Client::reservations() -> Result<ReservationListResponse, ClientError>`、`reservation(name) -> Result<Option<ReservationResponse>, _>`、`create_reservation(&ReservationCreateRequest)`、`update_reservation(name, &ReservationUpdateRequest)`、`release_reservation(name) -> Result<bool, _>`
  - `timearg::parse_time(value: &str, now: Timestamp, zone: &TimeZone) -> Result<Timestamp, String>`(日付、オフセットなしの日時はローカル、オフセット付きはそのまま。`status --since` の日時部分と同じ規則)と `timearg::parse_duration(value: &str) -> Result<u32, String>`(`3d`、`12h`、`90m`、`1d12h`。秒数で返す。0 と小数は不可)
  - `table::reservation_table(list: &ReservationListResponse) -> String`、`table::reservation_detail(r: &ReservationResponse) -> String`
  - コマンド(設計書 §10 のとおり): `qjob reservation create|list|show|update|leave|release`、`qjob admin set-resources --reservation-mode admin|self --reservation-max-gpus N|none --reservation-max-time DURATION|none`(`none` は 0 として送る)
- `NAME` を省いたときは、`whoami` の結果と一覧から、自分がメンバーである予約を探す。なければ `You are not a member of any reservation.` で終了コード 1。
- `leave` は、自分だけを `remove_members` に入れた `PATCH` を送る。`release` と `leave` は `--yes` がなければ確認を求める(既存の確認の流儀に合わせる)。
- 一覧の列: `NAME OWNER MEMBERS STATE GPUS CPUS MEM UNTIL`。番号は `id_ranges` で `24-47` の形に、メモリは既存の単位表示に揃える。`UNTIL` は、期限の時刻(UTC)、無期限は `forever`、有効化を待つ `--for` は `3d after ready`。待機中の行の下に、塞いでいるジョブごとの `waiting for job <id> (<user>): GPU 1, CPU 0-7`、メモリ不足があれば `waiting for <N> of shared memory`、最後に `ready by <時刻> at the latest` か `no estimate: job <id> has no walltime` を出す。予約がなければ `No reservations.`。
- 文字列の制御文字は、既存の `shown()` で無害化する。

- [ ] **Step 1: 失敗するテストを書く。** `timearg`: `2026-12-12`、`2026-12-12T18:00`(JST のゾーンを渡して UTC 09:00 になること)、`2026-12-12T18:00Z`、`3d` = 259200、`1d12h` = 129600、`0h` と `1.5h` と空文字はエラー。`table`: 有効と待機中(塞いでいるジョブ 2 件、見込みあり)、見込みなし、メモリ待ち、予約なし、制御文字入りの名前を insta で。`client.rs`: 5 つのメソッドが正しいメソッド・パス・本文を送り、404 を `None` / `false` にすること(既存の流儀で)。`cli.rs`: 引数の解釈(`--gpu-ids` と `--gpus` の排他、期限の 3 択が必須、`update` に `--gpus` がないこと)、`--help` に `reservation` が載ること。
- [ ] **Step 2: 失敗を確かめる** — Run: `cargo test -p qjob-client -p qjob`
- [ ] **Step 3: 実装する。** `status --since` は `timearg` を使うように直し、既存のテストを変えずに通す。
- [ ] **Step 4: 通ることを確かめる** — Run: `scripts/check.sh`
- [ ] **Step 5: コミット** — `Add the qjob reservation commands`

---

### Task 11: 既存の表示への反映(設計書 §10)

**Files:**
- Modify: `crates/qjob-cli/src/table.rs`、`cmd/resources.rs`、`cmd/status.rs`、`cmd/submit.rs`、`dashboard/mod.rs`、`dashboard/view.rs`
- Test: 各ファイルの `mod tests` とスナップショット

**Interfaces:**
- Consumes: Task 6 の追加フィールド、Task 10 の `Client::reservations()` と表の補助関数。
- Produces: 表示だけ。新しい公開 API はない。

- `qjob resources`: 予約が 1 つ以上あるときだけ、NUMA の表の前に枠ごとの表を足す。行は `shared` と各予約、列は `SCOPE GPUS CPUS MEM USED`(`USED` は `GPU 1/2, CPU 4/24, 16G/250G` の形)。`cmd/resources.rs` は `resources()` と `reservations()` を呼ぶ。予約がなければ出力は今と 1 文字も変わらない。
- `qjob status <id>`: 詳細に `Reservation` 行(値があるとき)と `Waiting` 行(`reservation is pending` / `does not fit the reservation` / `does not fit the shared pool`)。一覧では、`reservation` を持つジョブが 1 つでもあるときだけ `RSV` 列を足す。
- `qjob submit`: 応答の `reservation` があれば `Reservation: <name>` を 1 行足す。`wait_reason` が `reservation_pending` なら、その予約を読んで `ready by …` か `no estimate` を続ける。
- `qjob dash`: `DashData` に予約の一覧を足し、予約があるときだけ `Reservations` 区画を出す(名前、メンバー、状態、GPU、期限、待機中なら見込み時刻)。取得に失敗しても他の区画は出す(既存のエラーの扱いに合わせる)。古いサーバー(404)では区画を出さない。

- [ ] **Step 1: 失敗するテストを書く。** スナップショット: 予約 2 件のある `resources_view`、`Reservation` と `Waiting` の入った `job_detail`、`RSV` 列のある `job_table`、予約区画のあるダッシュボード(有効 1 件・待機 1 件)、狭い端末でパニックしないこと。既存のスナップショットは 1 つも変わらないこと。
- [ ] **Step 2: 失敗を確かめる** — Run: `cargo test -p qjob`
- [ ] **Step 3: 実装する**
- [ ] **Step 4: 通ることを確かめる** — Run: `scripts/check.sh`。`git status` で、既存の `.snap` に変更がないことを確かめる。
- [ ] **Step 5: コミット** — `Show reservations in resources, status, submit and the dashboard`

---

### Task 12: 通し試験と文書(設計書 §11、§12)

**Files:**
- Modify: `crates/qjob-cli/tests/e2e.rs`(必要なら `tests/common/`)
- Modify: `README.md`、`README.ja.md`、`docs/smoke-test.md`、`docs/smoke-test.ja.md`、`skills/qjob/SKILL.md`

**Interfaces:**
- Consumes: これまでの全タスク。

- [ ] **Step 1: 通し試験を書く**(既存の `e2e.rs` の流儀で、実物のデーモンと CLI を使う。ユーザーは実行者 1 人なので、「他人のジョブ」は DB に直接入れた別ユーザー名の `running` の行で表す)

```rust
async fn a_reservation_waits_for_a_foreign_job_then_confines_its_members()
    // 1. 資源: CPU 4、GPU 0,1、メモリ 4096。別ユーザーの running のジョブが GPU 1 と CPU 2,3 を持つ(walltime あり)。
    // 2. `qjob reservation create --gpu-ids 1 --for 1h` → 出力に pending、waiting for job、ready by。
    // 3. `qjob submit`(GPU 1 枚)→ 出力に Reservation、`qjob status <id>` に reservation is pending。ジョブは queued のまま。
    // 4. 別ユーザーの行を finished にする → 次の処理で予約が active、ジョブが起動し、assigned_gpus == [1]、assigned_cpus ⊆ {2,3}。
    // 5. `qjob reservation release --yes` → 一覧が No reservations.、ジョブは最後まで動いて done。
```

- [ ] **Step 2: 失敗しないことを確かめる** — Run: `DATABASE_URL=$(scripts/dev-db.sh url) cargo test -p qjob --test e2e`。落ちたら、原因がどのタスクにあるかを突き止めて直す。
- [ ] **Step 3: README を直す**(英語と日本語の両方)
  - 「主な機能」に 1 項目。
  - 新しい節「資源の予約 / Resource reservations」: 何のためのものか、作成・一覧・変更・解放の例、待機と理由の読み方、CPU とメモリの既定値(GPU の区画)、期限(`--until` はローカル時刻、`--for` は有効化から)、2 つのモードと上限、メンバーと「抜ける」、予約に収まらないジョブの扱い。
  - 「管理コマンド」の `set-resources` の行、「資源の表示」「ジョブの状態の表示」「ダッシュボード」の説明、「REST API の概要」の表。
  - 「スケジューリングの方式」: 処理を枠ごとに行うこと。「予約ウィンドウ / reservation window」を「バックフィル ウィンドウ / backfill window」に呼び替える。
  - 「運用上の注意と制限」: バックフィルの見積もりは予約の終了・有効化を織り込まないこと(設計書 §7.3)、見込みなしの待機は自動では解消しないこと、予約はスケジューリングだけを縛ること。
- [ ] **Step 4: スモークテストとスキルを直す。** `docs/smoke-test.md`(英日)に、実機での予約の手順(2 人のユーザーで、他人のジョブが動いている GPU を予約し、待機 → 有効化 → `CUDA_VISIBLE_DEVICES` と `cpuset` が予約の番号に収まること → 期限切れ)を足す。`skills/qjob/SKILL.md` に、投入の前に `qjob reservation list` を見ること、待ち理由の読み方、予約を作るのは利用者に頼まれたときだけにすることを足す。
- [ ] **Step 5: 全体を確かめる** — Run: `scripts/check.sh`。あわせて `scripts/dev-env.sh` を通してデーモンを起動し、`qjob reservation create` → `list` → `show` → `release` を手で 1 回流して、出力が設計書 §10 のイメージに沿うことを確かめる。
- [ ] **Step 6: コミット** — `Document reservations and cover them end to end`
