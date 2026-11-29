<!-- このドキュメントは src-tauri/src/rpc/spec.rs の表から作る。直すときは表を直して再生成する -->

# 手伝いで相手に何をされうるか

設定の手伝いで、手伝う人が手伝われる人のアプリに対してできる操作の一覧。

手伝いは、手伝われる人が相手を選んで頼み、頼まれた人が「手伝う」と答えると始まる。始まったあとは、手伝う人の手元に相手のアプリと同じ画面が
別のウィンドウで開き、そこでの操作が相手のアプリに届く。1 つ 1 つの操作は聞かれない。かわりに、届いた操作を相手のアプリが
1 件ずつ、この表で判定する。表に無い操作は呼べない。手伝いは、手伝われる人がいつでも止められる。止める・どちらかが退室する・
接続が切れるのどれかで終わり、アプリを起動し直しても続かない。

手伝いのあいだ、手伝われる人の画面には、手伝っている人の名前と「止める」、何もされないまま手伝いが終わるまでの残り時間が出続ける。
ルームのチャットには、手伝いの開始と終了、音声の設定の変更が記録される（ミュートや音量の変更は記録されない）。
手伝う人がマイクのミュートを解除することは止めない。かわりに、手伝われる人の画面にすぐ知らせ、手伝いの記録（手伝われる人だけが見られる
別のウィンドウ）に時刻つきで残す。手伝いが終わると、変わった設定の名前を示し、1 回で手伝いの前に戻せる。手伝う人が何も変えないまま
30 分たつと、手伝いは自動で終わる。

手伝う人には、次のものは渡らない。

- 音声機器のデバイス ID（機器は名前で見え、手伝いのあいだだけの仮の名前で選ぶ）
- 操作が失敗したときのエラーの文面（音声の設定が変えられなかったときは、機器が無い・値が使えない・保存できない、のどれかだけが伝わる）
- ほかの参加者のネットワークアドレス

## できる操作

| 操作 | 内容 |
|------|------|
| `greet` | 動作確認用のあいさつ |
| `session_get` | 接続・入室の状態を読む |
| `signaling_get_chat_messages` | チャットの履歴を読む |
| `help_presence` | 手伝う人が、いま指している部品とフォーカスしている部品を、相手の画面に伝える |
| `settings_get` | 音声の設定を読む |
| `settings_change` | 音声の設定を変える |
| `streaming_status` | 音声の状態（レベル・遅延・統計）を読む |
| `delay_measure_status` | 機器の遅延の測定の進み具合と、いまの機器で測った値を読む |
| `streaming_set_mute` | 自分のマイクをミュートする・戻す |
| `streaming_get_mute` | 自分のマイクのミュートの状態を読む |
| `streaming_set_monitoring` | 自分の音のモニターを切り替える |
| `streaming_get_input_level` | 入力のレベルを読む |
| `mixer_get` | ミキサーのフェーダーの位置を読む |
| `mixer_set_local_volume` | 自分のマイクの音量を変える |
| `mixer_set_local_pan` | 自分のマイクの左右の位置を変える |
| `mixer_set_peer_volume` | 相手ごとの音量を変える |
| `mixer_set_peer_pan` | 相手ごとの左右の位置を変える |
| `mixer_set_peer_muted` | 相手ごとの音を消す・戻す |
| `streaming_set_master_volume` | 全体の音量を変える |
| `streaming_get_master_volume` | 全体の音量を読む |
| `config_list_presets` | プリセットの一覧を読む |
| `config_get_preset` | プリセットの内容を読む |
| `config_get_peer_name` | 自分の表示名を読む |
| `config_set_peer_name` | 自分の表示名を変える |
| `config_get_sample_rate` | サンプルレートの設定を読む |
| `config_get_transmit_channels` | 送信チャンネル数の設定を読む |
| `config_get_language` | 表示の言語を読む |
| `config_set_language` | 表示の言語を変える |
| `diagnostics_run_complete` | 診断を全部走らせる |
| `diagnostics_run_network` | ネットワークの診断を走らせる |
| `diagnostics_run_audio` | 音声の診断を走らせる |
| `diagnostics_run_cpu` | CPU の診断を走らせる |
| `diagnostics_get_recommended_preset` | 診断からおすすめのプリセットを読む |
| `diagnostics_check_zero_latency` | ゼロレイテンシーモードが使えるかを調べる |
| `usage_preview` | 利用状況として送る内容の見本を読む |
| `usage_previous_hang` | 前回終了できなかった記録が残っているかを読む |
| `usage_previous_hang_attaches_log` | その記録を送るとき診断ログも添えるかを読む |

## できない操作

チャットの送信・リアクション、退室とルームの移動、接続先と利用状況の送信の設定、
ウィンドウの操作、ほかの人への手伝いの依頼は、手伝う人にはできない。診断ログや画面を読み書きする操作は、
この手伝いには無い。

| 操作 | 内容 |
|------|------|
| `session_connect` | サーバーへの接続を最初からやり直す |
| `session_create` | ルームを作って入る |
| `session_join` | ルームに参加する |
| `session_leave` | ルームから退室する |
| `session_reconnect` | 切れたシグナリングを繋ぎ直して、ルームに入り直す |
| `signaling_send_chat` | チャットを送る |
| `signaling_add_reaction` | チャットにリアクションを付ける |
| `signaling_remove_reaction` | チャットのリアクションを外す |
| `signaling_toggle_reaction` | チャットのリアクションを付け外しする |
| `chat_open_link` | チャットに書かれた Web のアドレスをブラウザで開く |
| `settings_help_ask` | 設定の手伝いを頼む |
| `settings_help_answer` | 設定の手伝いの依頼に答える |
| `settings_help_begin` | 設定の手伝いを始める |
| `settings_help_stop` | 設定の手伝いを止める |
| `buffer_request_ask` | 相手に、自分の音を受けるバッファを増やすよう頼む |
| `buffer_request_withdraw` | 相手へのバッファの頼みを取り下げる |
| `buffer_request_answer` | 相手からのバッファの頼みを受ける・断る |
| `buffer_request_restore` | 受けたバッファの頼みを元に戻す |
| `buffer_request_snapshot` | バッファの頼みの状況を読む |
| `buffer_request_set_policy` | バッファの頼みを受けるかを変える |
| `delay_measure_start` | 機器の遅延の測定を始める |
| `delay_measure_cancel` | 機器の遅延の測定を止める |
| `streaming_reconnect` | 音声の接続を張り直す |
| `streaming_hold_mute` | 確認を出している間、マイクをミュートし相手の音を止めておく・やめて元に戻す |
| `recording_start` | ルームの音の録音を始める |
| `recording_stop` | ルームの音の録音を止める |
| `recording_status` | 録音の状態（経過時間・保存したファイル名）を読む |
| `recording_open_folder` | 録音を保存したフォルダを開く |
| `alignment_set` | 録音・配信の音を人ごとの遅れで揃えるかと、基準・補正を決める |
| `alignment_status` | 録音・配信の音を揃える設定と、人ごとの遅れの見積もりを読む |
| `streaming_set_peer_buffer` | 相手ごとの受信バッファを決める・プリセットに戻す |
| `app_environment` | アプリの版・ビルドの種類・OS・メモリ・音声ホストを読む |
| `config_load` | 設定ファイルの全体を読む |
| `config_set_usage_reporting` | 利用状況の送信をオン・オフする |
| `config_get_server_url` | 接続先のサーバーを読む |
| `config_set_server_url` | 接続先のサーバーを変える |
| `config_get_effective_server_url` | 実際に使う接続先を読む |
| `config_set_ask_name_on_entry` | 入室前に名前を確認するかを変える |
| `config_set_voice_priority` | 音声のパケットに優先の印を付けるかを変える |
| `config_set_open_router_port` | ルーターにポートを開けてもらうかを変える |
| `terms_get` | 利用規約の本文と、同意済みかを読む |
| `terms_get_license` | ライセンスの本文を読む |
| `terms_accept` | 利用規約に同意する |
| `terms_open_page` | プライバシーの説明・お知らせのページをブラウザで開く |
| `update_notice_get` | 自分で入れ替えられない配布形態に、新しい版が出ているかを読む |
| `update_status` | 実行中の版と、このビルドで更新について何ができるかを読む |
| `update_check` | 新しい版が出ているかを、いま確かめる |
| `update_install` | 新しい版を入れて再起動する（セッション中は断る） |
| `update_startup_progress` | 起動前の更新がどこまで進んだかを読む |
| `update_startup_skip` | 起動前の更新を待たずにアプリを開く |
| `update_app_ready` | メインの画面が出たことを伝える（入れたばかりの版を残すかの判断に使う） |
| `window_quit_app` | 退室したあとに、アプリを終了する |
| `window_open_settings` | 設定ウィンドウを開く |
| `window_close_settings` | 設定ウィンドウを閉じる |
| `window_toggle_chat` | チャットウィンドウを開閉する |
| `window_show_chat` | チャットウィンドウを出す |
| `window_hide_chat` | チャットウィンドウを隠す |
| `window_session_connected` | セッション中のウィンドウ構成に切り替える |
| `window_session_disconnected` | セッション前のウィンドウ構成に戻す |
| `window_is_in_session` | セッション中かを読む |
| `window_focus` | ウィンドウを前面に出す |
| `window_resize_main` | メインウィンドウの大きさを変える |
| `log_frontend` | 画面のログを診断ログに書く |
| `log_open_dir` | 診断ログのフォルダを開く |
| `usage_send_previous_hang` | 前回終了できなかった記録を送る・捨てる |
| `report_problem_preview` | 問題の報告として送る診断ログの見本を読む |
| `report_problem_send` | 問題を報告する（診断ログとコメントを送る） |
