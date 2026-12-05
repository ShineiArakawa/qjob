# qjob ドキュメント

English: [index.md](index.md) · [README に戻る](../README.ja.md)

[README](../README.ja.md) には、概要と、動く環境を作るまでの最短の手順があります。以下のページでは、それぞれの話題を詳しく説明します。

## 利用者向け

| ページ | 内容 |
| --- | --- |
| [ジョブスクリプト](job-scripts.ja.md) | `#QJOB` ディレクティブと、ジョブの実行環境(環境変数、`PATH`、作業ディレクトリ、ログファイル) |
| [コマンドライン](cli.ja.md) | `submit`、`status`、`cancel`、`log`、`resources`、`dash` と、シェル補完 |
| [ジョブの状態とメモリ上限](job-lifecycle.ja.md) | ジョブの状態、失敗の理由、メモリ上限、記録されるピークメモリ |
| [資源の予約](reservations.ja.md) | GPU、CPU、メモリを、期限を決めて特定のユーザーのために確保する方法 |

## 管理者向け

| ページ | 内容 |
| --- | --- |
| [インストールと初期設定](installation.ja.md) | 必要なもの、ビルド、PostgreSQL、初期設定の 5 つのコマンド、実行ファイルの更新 |
| [管理](administration.ja.md) | 管理コマンド、ユーザーとトークン、デーモンと再起動、systemd を使わない起動、TLS |
| [設定](configuration.ja.md) | 環境変数と env ファイル |
| [Python 版からの移行](migrating-from-python.ja.md) | qjob 1.x のサーバーを 2.x へ移す手順と、変更点 |

## リファレンス

| ページ | 内容 |
| --- | --- |
| [スケジューリング](scheduling.ja.md) | 優先度とエージング、バックフィル、GPU の配置、NUMA を踏まえた配置 |
| [REST API](api.ja.md) | エンドポイント、レコード、エラー |
| [運用上の注意と制限](limitations.ja.md) | qjob が行わないことと、運用で気をつけること |

## 目的から探す

| したいこと | 読むページ |
| --- | --- |
| ジョブに GPU、メモリ、時間を要求する | [ディレクティブ一覧](job-scripts.ja.md#ディレクティブ一覧) |
| ジョブの中で conda 環境や自分の `PATH` を使う | [実行環境](job-scripts.ja.md#実行環境) |
| サーバーの空きを見る | [資源の表示](cli.ja.md#資源の表示) |
| ジョブが待機中のままである理由を知る | [スケジューリング](scheduling.ja.md)、[GPU の配置](scheduling.ja.md#gpu-の配置)、[予約の中のジョブ](reservations.ja.md#予約の中のジョブ) |
| ジョブが失敗した理由を知る | [ジョブの状態](job-lifecycle.ja.md#ジョブの状態) |
| 適切な `--mem` を決める | [メモリ上限](job-lifecycle.ja.md#メモリ上限) |
| 期限を決めて GPU をグループで確保する | [資源の予約](reservations.ja.md) |
| ユーザーを追加する | [ユーザーとトークン](administration.ja.md#ユーザーとトークン) |
| qjob が管理する CPU、GPU、メモリを変更する | [ノードの資源の設定](installation.ja.md#5-ノードの資源の設定) |
| 利用者が自分で予約を作れるようにする | [予約できる人](reservations.ja.md#予約できる人) |
| ジョブを止めずに qjob を更新する | [実行ファイルの更新](installation.ja.md#実行ファイルの更新)、[デーモンとジョブと再起動](administration.ja.md#デーモンとジョブと再起動) |
| API を HTTPS で提供する | [TLS](administration.ja.md#tls) |
| プログラムから qjob を呼ぶ | [REST API](api.ja.md) |
