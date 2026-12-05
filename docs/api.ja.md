# REST API

[ドキュメントの目次](index.ja.md) · English: [api.md](api.md)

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
| `GET` | `/resources` | 設定された資源と使用中の資源、空いている GPU ID、連続する空き GPU ID の最大ブロック、メモリ上限の設定(`enforce_mem`、`mem_enforced`)、NUMA ノード、予約の設定(`reservation_mode`、`reservation_max_gpus`、`reservation_max_sec`)、共有分(`shared`)を読みます。それ以外のフィールドは、ノード全体を表します。 |
| `PUT` | `/resources` | 資源の上限と予約の設定(`reservation_mode`。`reservation_max_gpus` と `reservation_max_sec` は 0 で上限をなくします)を更新します。管理者のみ。予約が持っている GPU ID や CPU ID を管理対象から外す変更と、メモリを予約の合計より少なくする変更は拒否します(409)。 |
| `GET` | `/reservations` | 予約の一覧と、予約の設定(`mode`、`max_gpus`、`max_sec`)を返します。 |
| `POST` | `/reservations` | 予約を作成します。`admin` モードでは管理者のみ、`self` モードでは誰でも(自分が持ち主になります)。 |
| `GET` | `/reservations/{name}` | 予約を 1 件取得します。 |
| `PATCH` | `/reservations/{name}` | 予約を変更します。指定した項目だけが変わります。呼び出し側自身だけをメンバーから外す要求は、「抜ける」として扱います。 |
| `DELETE` | `/reservations/{name}` | 予約を解放します。 |
| `GET` | `/health` | 生存確認。トークン不要。 |
| `GET` | `/openapi.json` | OpenAPI 3.1 の仕様。トークン不要。 |
| `GET` | `/docs` | 対話的な文書(Scalar UI)。トークン不要。このページは CDN からスクリプトを読み込みます。 |

ジョブの記録には、`id`、`user`、`name`、`status`、要求(`req_cpus`、`req_gpus`、`req_mem_mb`、`walltime_sec`、`priority`)、時刻(`submitted_at`、`started_at`、`finished_at`)、`exit_code`、`workdir`、ログのパス(`log_stdout`、`log_stderr`)、`assigned_cpus`、`assigned_gpus`、`fail_reason`、`peak_mem_mb`(何も採取できなかったときは null)、`script_path`(シンボリックリンクを解決したスクリプトの絶対パス)、`reservation`(待機中のジョブが属する予約、または実行中のジョブを起動した予約。共有分なら null)、`wait_reason`(順番待ち以外の理由で待っている待機中のジョブについて、`reservation_pending`、`exceeds_reservation`、`exceeds_shared` のいずれか。それ以外は null)があります。

予約の記録には、`name`、`owner`、`members`(持ち主を含みます)、`gpu_ids`、`cpu_ids`、`mem_mb`、`status`(`pending` か `active`)、`created_at`、`activated_at`、`expires_at`(無期限のとき、および `--for` の予約が有効になる前は null)、`duration_sec`(`--for` の長さ。数え始める前だけ)、使用量(`used_gpus`、`used_cpus`、`used_mem_mb`)、`free_gpu_ids` が含まれます。待機中の予約では、待っているものも加わります。`blockers`(ジョブごとに `job_id`、`user`、持っている `gpus` と `cpus`、`ends_by`)、`mem_shortfall_mb`、`ready_by`(見込みがなければ null)です。

エラーは RFC 9457 の Problem Details 文書(`application/problem+json`)で、メッセージは `detail` に入ります。`Authorization` ヘッダーがないか形式が誤っている場合は 401 で、`Invalid or missing token.` を返します。真偽値のクエリパラメータは `true` と `false` だけを受け付けます(`all_users=1` は 422)。リクエストボディが大きすぎる場合は 413 です。予約については、モードが許さない呼び出し側には 403、存在しない名前には 404、ほかの予約との重なり、ほかの予約のメンバー、資源設定との衝突には 409、形式の誤った値や上限を超える値には 422、OS ユーザーでない持ち主やメンバーには(`POST /auth/token` と同じく)400 を返します。`detail` には、妨げになっているもの(ほかの予約の名前、持ち主、期限や、指定できる上限など)を示します。

リクエストの例:

```bash
curl -H "Authorization: Bearer $(cat ~/.config/qjob/token)" \
  http://127.0.0.1:8000/jobs
```
