# 設定

[ドキュメントの目次](index.ja.md) · English: [configuration.md](configuration.md)

qjob の設定は環境変数で行います。環境変数は、環境そのものか env ファイルで設定します。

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
| `QJOB_PEER_CHECK` | `on` または `off`。デーモンのあるホストからの接続で、トークンをその持ち主のプロセスからに限って受け付けるかどうか([トークンと接続元のユーザー](administration.ja.md#トークンと接続元のユーザー)を参照)。 | `on` |

Python 版の `QJOB_DB_POOL_ENABLED` と `QJOB_DB_MAX_OVERFLOW` は受け付けますが、無視します。プールは常に使います。

## env ファイル

すべてのコマンドは `--env-file <FILE>` を受け付け、そのファイルから変数を読み込みます。既定はカレントディレクトリの `.env` です。

- **優先順位。** すでに環境にある変数は、ファイルより優先されます。
- **ファイルがない場合と壊れている場合。** ファイルがなければ無視します。`--env-file` で指定したファイルを読めない場合や、解析できない行がある場合はエラーになります(`qjob admin daemon` では、systemd が再起動しないよう、終了コード 78 で終了します)。既定の `.env` では、そのような行に警告を出し、残りの行を使います。メッセージにはファイル名と行番号を示し、行の内容は出しません。
- **既定の `.env` は自分のものだけ。** 既定の `.env` を読むのは、そのファイルが実行したユーザーか root のもので、ほかの誰も書き込めない場合だけです(グループの書き込み権は、そのグループがユーザー自身のプライマリグループなら構いません)。そうでなければ、警告を出して無視します。このファイルは、トークンの送り先や、管理コマンドが使うデータベースを決めます。一方、カレントディレクトリは誰のものでもありえます。`--env-file` で指定したファイルは、常に読みます。
- **ファイルは qjob 自身の設定。** 項目は `qjob` プロセスの環境にエクスポートされないので、クライアント用の `HTTPS_PROXY` や `SSL_CERT_FILE` などの変数は、実際の環境で設定しなければなりません。例外はデーモンで、デーモンは env ファイルの項目をジョブに渡します([実行環境](job-scripts.ja.md#実行環境)を参照)。
- **構文。** ファイルは dotenvy で読みます。各行は `NAME=value`、コメント、空行のいずれかです。`$`、空白、バックスラッシュを含む値は、シングルクォートで囲んでください。python-dotenv との違いは、[Python 版からの変更点](migrating-from-python.ja.md#python-版からの変更点)にまとめています。
