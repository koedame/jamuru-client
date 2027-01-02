//! The permission table: which portal may call which method.
//!
//! This is the one place that says what each way into the app may do. A row is
//! a method, a column is a portal. A method that is not in the table cannot be
//! called from any portal, and the list Tauri routes commands from
//! ([`invoke_handler`]) is built from the same rows, so a command cannot be
//! registered without deciding who may call it.
//!
//! Change a row's access and the generated public document
//! (`docs/remote-permissions.md`) stops matching until it is
//! regenerated, which is what keeps a change of range visible in review.

/// A way into the app.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Portal {
    /// The app's own webview (IPC).
    #[cfg_attr(not(test), allow(dead_code))]
    Screen,
    /// The E2E control channel on loopback (`e2e-control` builds only).
    #[cfg_attr(not(feature = "e2e-control"), allow(dead_code))]
    Loopback,
    /// Remote debugging through the relay (beta builds only).
    #[cfg_attr(not(feature = "debug-remote"), allow(dead_code))]
    Debug,
    /// Someone helping with this app's settings, through the relay.
    Help,
}

/// The set of portals a method may be called from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Access(u8);

impl Access {
    pub const HELP: Access = Access(8);

    /// Every portal.
    pub const ALL: Access = Access(15);
    /// Every portal but settings help: the method would act outside the range
    /// a person who is helping has been trusted with.
    pub const NO_HELP: Access = Access(7);
    /// The app's own webview and settings help, for what the two ends of a
    /// help say to each other.
    pub const SCREEN_AND_HELP: Access = Access(9);
    /// Only the app's own webview.
    pub const SCREEN_ONLY: Access = Access(1);
    /// The two portals that exist to test and debug the app.
    #[cfg(feature = "debug-tools")]
    pub const TOOLS: Access = Access(6);

    pub const fn allows(self, portal: Portal) -> bool {
        let bit = match portal {
            Portal::Screen => 1,
            Portal::Loopback => 2,
            Portal::Debug => 4,
            Portal::Help => 8,
        };
        self.0 & bit != 0
    }
}

/// How a method is carried out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A Tauri command, called through the webview's IPC exactly as the UI
    /// calls it, so the IPC's own checks stay in the path.
    App,
    /// Implemented in Rust, with no webview call.
    #[cfg_attr(not(feature = "debug-tools"), allow(dead_code))]
    Native,
}

/// One row of the table.
#[derive(Debug, Clone, Copy)]
pub struct Method {
    pub name: &'static str,
    pub access: Access,
    pub kind: Kind,
    /// Whether it starts talking to the network on its own (opens a
    /// connection or sends a request), as opposed to using one a gated command
    /// opened. The app does not talk to the network before the user has agreed
    /// to the terms of use, so every such command must refuse until then (see
    /// `a_command_that_starts_talking_to_the_network_refuses_before_the_terms`).
    #[cfg_attr(not(test), allow(dead_code))]
    pub network: bool,
    /// What it does, in the words of the public document.
    #[cfg_attr(not(test), allow(dead_code))]
    pub summary: &'static str,
}

/// The name of a command from its path: the last segment.
macro_rules! last_ident {
    ($last:ident) => {
        stringify!($last)
    };
    ($first:ident :: $($rest:ident)::+) => {
        last_ident!($($rest)::+)
    };
}

/// Reads the optional `network` mark of a row: `[Access::ALL, network]`.
macro_rules! network_mark {
    () => {
        false
    };
    (network) => {
        true
    };
}

/// Declares the app's commands: builds [`APP_METHODS`] and [`invoke_handler`]
/// from one list, so the two cannot disagree. A row marked `network` starts
/// talking to the network on its own.
macro_rules! app_commands {
    ($( [$access:expr $(, $network:ident)?] $summary:literal $($seg:ident)::+ ; )*) => {
        /// The app's Tauri commands with who may call them.
        pub const APP_METHODS: &[Method] = &[
            $( Method {
                name: last_ident!($($seg)::+),
                access: $access,
                kind: Kind::App,
                network: network_mark!($($network)?),
                summary: $summary,
            } ),*
        ];

        /// What Tauri routes an IPC call through.
        pub fn invoke_handler() -> impl Fn(tauri::ipc::Invoke<tauri::Wry>) -> bool + Send + Sync + 'static {
            tauri::generate_handler![ $( $($seg)::+ ),* ]
        }
    };
}

app_commands! {
    [Access::ALL] "動作確認用のあいさつ" crate::greet;

    // Getting into a room is the session's, one command per step. Reading it
    // is open to a helper - the room is theirs to see - but
    // they may not move or speak for the person.
    [Access::ALL] "接続・入室の状態を読む" crate::session::session_get;
    [Access::NO_HELP, network] "サーバーへの接続を最初からやり直す" crate::session::session_connect;
    [Access::NO_HELP, network] "ルームを作って入る" crate::session::session_create;
    [Access::NO_HELP, network] "ルームに参加する" crate::session::session_join;
    // A link is taken by whoever asks first, so only the person's own screen may.
    [Access::SCREEN_ONLY] "届いた招待リンクを受け取る（受け取ると無くなる）" crate::links::invite_link_take;
    [Access::NO_HELP, network] "ルームから退室する" crate::session::session_leave;
    [Access::NO_HELP, network] "切れたシグナリングをつなぎ直して、ルームに入り直す" crate::session::session_reconnect;

    [Access::NO_HELP] "チャットを送る" crate::signaling::signaling_send_chat;
    [Access::ALL] "チャットの履歴を読む" crate::signaling::signaling_get_chat_messages;
    [Access::NO_HELP] "チャットにリアクションを付ける" crate::signaling::signaling_add_reaction;
    [Access::NO_HELP] "チャットのリアクションを外す" crate::signaling::signaling_remove_reaction;
    [Access::NO_HELP] "チャットのリアクションを付け外しする" crate::signaling::signaling_toggle_reaction;
    // What is opened is picked by a click on a participant's text, on the app's own screen only.
    [Access::SCREEN_ONLY] "チャットに書かれた Web のアドレスをブラウザで開く" crate::chat_link::chat_open_link;
    // Starting and stopping a help is the person's own.
    [Access::NO_HELP] "設定の手伝いを依頼する" crate::signaling::settings_help_ask;
    [Access::NO_HELP] "設定の手伝いの依頼に答える" crate::signaling::settings_help_answer;
    [Access::NO_HELP] "設定の手伝いを始める" crate::signaling::settings_help_begin;
    [Access::NO_HELP] "設定の手伝いを止める" crate::signaling::settings_help_stop;
    // The window a helper works in reaches the helped app's methods through
    // this; a helped app's own help portal may not start a help of its own.
    [Access::NO_HELP] "手伝いの画面から、手伝っている相手のアプリの操作を呼ぶ" crate::help_link::help_call;
    [Access::NO_HELP] "手伝いの画面が、いま誰を手伝っているかを読む" crate::help_link::help_window_info;
    // What a help did is the helped person's to read and to undo.
    [Access::NO_HELP] "手伝いの記録を読む" crate::help_record::help_record_get;
    [Access::NO_HELP] "手伝いで変わった音声の設定を、手伝いの前に戻す" crate::help_record::help_undo;
    [Access::NO_HELP] "手伝いの記録を読み終えて、片付ける" crate::help_record::help_record_dismiss;
    [Access::NO_HELP] "手伝いの記録のウィンドウを開く" crate::help_record::help_log_window_open;
    [Access::NO_HELP] "手伝いの記録のウィンドウから、手伝いを止めるよう画面に伝える" crate::help_record::help_stop_request;
    // What the two ends of a help tell each other of where they are looking:
    // parts and places only, ten a second at most. Only a helper
    // sends the first; only the person's own screen publishes the second.
    [Access::HELP] "手伝う人が、いま指している部品とフォーカスしている部品を、相手の画面に伝える" crate::help_presence::help_presence;
    [Access::NO_HELP] "手伝われる人の画面が、いま指している部品とフォーカスしている部品を、手伝う人の窓に伝える" crate::help_presence::help_presence_publish;

    // Asking another participant to buffer one's audio for longer, and answering such an ask, is
    // the person's own.
    [Access::NO_HELP] "相手に、自分の音を受けるバッファを増やすよう依頼する" crate::signaling::buffer_asks::buffer_request_ask;
    [Access::NO_HELP] "相手へのバッファの依頼を取り消す" crate::signaling::buffer_asks::buffer_request_withdraw;
    [Access::NO_HELP] "相手からのバッファの依頼を受ける・断る" crate::signaling::buffer_asks::buffer_request_answer;
    [Access::NO_HELP] "受けたバッファの依頼を元に戻す" crate::signaling::buffer_asks::buffer_request_restore;
    [Access::NO_HELP] "バッファの依頼の状況を読む" crate::signaling::buffer_asks::buffer_request_snapshot;
    [Access::NO_HELP] "バッファの依頼を受けるかを変える" crate::signaling::buffer_asks::buffer_request_set_policy;

    [Access::ALL] "音声の設定を読む" crate::settings::settings_get;
    [Access::ALL] "音声の設定を変える" crate::settings::settings_change;

    [Access::ALL] "音声の状態（レベル・遅延・統計）を読む" crate::streaming::streaming_status;
    // The measuring sound comes out of the person's speakers and the room hears
    // silence from them meanwhile, and the cable or the microphone is placed by
    // hand: starting it is the person's own. What it found is open to a helper.
    [Access::NO_HELP] "機器の遅延の測定を始める" crate::delay::delay_measure_start;
    [Access::NO_HELP] "機器の遅延の測定を止める" crate::delay::delay_measure_cancel;
    [Access::ALL] "機器の遅延の測定の進み具合と、いまの機器で測った値を読む" crate::delay::delay_measure_status;
    [Access::NO_HELP] "音声の接続を張り直す" crate::streaming::streaming_reconnect;
    [Access::ALL] "自分のマイクをミュートする・戻す" crate::streaming::streaming_set_mute;
    [Access::SCREEN_ONLY] "確認を出している間、マイクをミュートし相手の音を止めておく・やめて元に戻す" crate::streaming::streaming_hold_mute;
    [Access::ALL] "自分のマイクのミュートの状態を読む" crate::streaming::streaming_get_mute;
    // Whoever is in the room hears what a recording takes, so only the person at the screen starts one.
    [Access::SCREEN_ONLY] "ルームの音の録音を始める" crate::recording::recording_start;
    [Access::SCREEN_ONLY] "ルームの音の録音を止める" crate::recording::recording_stop;
    [Access::SCREEN_ONLY] "録音の状態（経過時間・保存したファイル名）を読む" crate::recording::recording_status;
    [Access::SCREEN_ONLY] "録音を保存したフォルダを開く" crate::recording::recording_open_folder;
    // What a recording or a stream carries is the person's own to decide, as recording is: the screen alone changes it.
    // What it rests on is open to read through the debug portal, like the other statuses.
    [Access::SCREEN_ONLY] "録音・配信の音を人ごとの遅れで揃えるかと、基準・補正を決める" crate::signaling::alignment::alignment_set;
    [Access::NO_HELP] "録音・配信の音を揃える設定と、人ごとの遅れの見積もりを読む" crate::signaling::alignment::alignment_status;
    [Access::ALL] "自分の音のモニターを切り替える" crate::streaming::streaming_set_monitoring;
    [Access::ALL] "入力のレベルを読む" crate::streaming::streaming_get_input_level;
    // Where the faders stand is the mixer's: a helper's screen draws the same
    // mixer as the person's own and moves the same faders.
    [Access::ALL] "ミキサーのフェーダーの位置を読む" crate::mixer::mixer_get;
    [Access::ALL] "自分のマイクの音量を変える" crate::mixer::mixer_set_local_volume;
    [Access::ALL] "自分のマイクの左右の位置を変える" crate::mixer::mixer_set_local_pan;
    [Access::ALL] "相手ごとの音量を変える" crate::mixer::mixer_set_peer_volume;
    [Access::ALL] "相手ごとの左右の位置を変える" crate::mixer::mixer_set_peer_pan;
    [Access::ALL] "相手ごとの音を消す・戻す" crate::mixer::mixer_set_peer_muted;
    // How long to buffer a participant is a trade of latency for stability; a helper has no say in it.
    [Access::NO_HELP] "相手ごとの受信バッファを決める・プリセットに戻す" crate::streaming::streaming_set_peer_buffer;
    [Access::ALL] "全体の音量を変える" crate::streaming::streaming_set_master_volume;
    [Access::ALL] "全体の音量を読む" crate::streaming::streaming_get_master_volume;

    [Access::NO_HELP] "アプリのバージョン・ビルドの種類・OS・メモリ・音声ホストを読む" crate::app_info::app_environment;

    // The whole config includes the server address and the rooms visited.
    [Access::NO_HELP] "設定ファイルの全体を読む" crate::config::config_load;
    // About the person's own file on their own machine.
    [Access::NO_HELP] "起動時に読めず、別名で残した設定ファイルの名前を読む" crate::config::config_get_set_aside_file;
    // Consent to send usage data is the person's own.
    [Access::NO_HELP] "利用状況の送信をオン・オフする" crate::config::config_set_usage_reporting;
    // Where the app connects is outside what a helper is trusted with.
    [Access::NO_HELP] "接続先のサーバーを読む" crate::config::config_get_server_url;
    [Access::NO_HELP] "接続先のサーバーを変える" crate::config::config_set_server_url;
    [Access::NO_HELP] "実際に使う接続先を読む" crate::config::config_get_effective_server_url;
    [Access::ALL] "プリセットの一覧を読む" crate::config::config_list_presets;
    [Access::ALL] "プリセットの内容を読む" crate::config::config_get_preset;
    // The rooms a person has been in is personal.
    [Access::ALL] "自分の表示名を読む" crate::config::config_get_peer_name;
    [Access::ALL] "自分の表示名を変える" crate::config::config_set_peer_name;
    // Whether the person is asked their name before entering a room is their own.
    [Access::NO_HELP] "入室前に名前を確認するかを変える" crate::config::config_set_ask_name_on_entry;
    // Whether the audio is marked as voice changes how the network treats the person's packets.
    [Access::NO_HELP] "音声のパケットに優先の印を付けるかを変える" crate::config::config_set_voice_priority;
    // Whether the router is asked to open a port for the app changes the person's home network.
    [Access::NO_HELP] "ルーターにポートを開けてもらうかを変える" crate::config::config_set_open_router_port;
    [Access::ALL] "サンプルレートの設定を読む" crate::config::config_get_sample_rate;
    [Access::ALL] "送信チャンネル数の設定を読む" crate::config::config_get_transmit_channels;
    [Access::ALL] "表示の言語を読む" crate::config::config_get_language;
    [Access::ALL] "表示の言語を変える" crate::config::config_set_language;

    // Agreeing to the terms is the person's own, from the app's own screen
    // only: neither a helper nor a testing portal agrees for them.
    [Access::NO_HELP] "利用規約の本文と、同意済みかを読む" crate::terms::terms_get;
    [Access::NO_HELP] "ライセンスの本文を読む" crate::terms::terms_get_license;
    [Access::SCREEN_ONLY] "利用規約に同意する" crate::terms::terms_accept;
    [Access::NO_HELP] "プライバシーの説明・お知らせのページをブラウザで開く" crate::terms::terms_open_page;

    [Access::ALL, network] "診断を全部走らせる" crate::diagnostics::diagnostics_run_complete;
    [Access::ALL, network] "ネットワークの診断を走らせる" crate::diagnostics::diagnostics_run_network;
    [Access::ALL] "音声の診断を走らせる" crate::diagnostics::diagnostics_run_audio;
    [Access::ALL] "CPU の診断を走らせる" crate::diagnostics::diagnostics_run_cpu;
    [Access::ALL, network] "診断からおすすめのプリセットを読む" crate::diagnostics::diagnostics_get_recommended_preset;
    [Access::ALL, network] "ゼロレイテンシーモードが使えるかを調べる" crate::diagnostics::diagnostics_check_zero_latency;

    // Only a version number, and only for the person's own screen: a helper's
    // screen is the helped app's, and a newer release is not theirs to act on.
    [Access::NO_HELP] "自分で入れ替えられない配布形態に、新しいバージョンが出ているかを読む" crate::updater::update_notice_get;
    // Looking is the person's own, like the notice above. Installing is too,
    // and only from the app's own screen: it restarts the app.
    [Access::NO_HELP] "実行中のバージョンと、このビルドで更新について何ができるかを読む" crate::updater::update_status;
    [Access::NO_HELP, network] "新しいバージョンが出ているかを、いま確かめる" crate::updater::update_check;
    [Access::SCREEN_ONLY, network] "新しいバージョンを入れて再起動する（セッション中は断る）" crate::updater::update_install;
    // Before the app opens there is only the app's own screen. The
    // main screen saying it is up is what keeps a version just installed, so
    // nothing else may say it.
    [Access::SCREEN_ONLY] "起動前の更新がどこまで進んだかを読む" crate::updater::startup::update_startup_progress;
    [Access::SCREEN_ONLY] "起動前の更新を待たずにアプリを開く" crate::updater::startup::update_startup_skip;
    [Access::SCREEN_ONLY] "メインの画面が出たことを伝える（入れたばかりのバージョンを残すかの判断に使う）" crate::updater::startup::update_app_ready;

    // The person's own windows: a helper's screen has its own.
    [Access::SCREEN_ONLY] "退室したあとに、アプリを終了する" crate::windows::window_quit_app;
    [Access::NO_HELP] "設定ウィンドウを開く" crate::windows::window_open_settings;
    [Access::NO_HELP] "設定ウィンドウを閉じる" crate::windows::window_close_settings;
    [Access::NO_HELP] "チャットウィンドウを開閉する" crate::windows::window_toggle_chat;
    [Access::NO_HELP] "チャットウィンドウを出す" crate::windows::window_show_chat;
    [Access::NO_HELP] "チャットウィンドウを隠す" crate::windows::window_hide_chat;
    [Access::NO_HELP] "ウィンドウを前面に出す" crate::windows::window_focus;
    [Access::NO_HELP] "メインウィンドウの大きさを変える" crate::windows::window_resize_main;
    [Access::NO_HELP] "画面のログを診断ログに書く" crate::logging::log_frontend;
    [Access::NO_HELP] "診断ログのフォルダを開く" crate::logging::log_open_dir;
    [Access::ALL] "利用状況として送る内容の見本を読む" crate::usage::usage_preview;
    [Access::ALL] "前回終了できなかった記録が残っているかを読む" crate::usage::usage_previous_hang;
    [Access::ALL] "その記録を送るとき診断ログも添えるかを読む" crate::usage::usage_previous_hang_attaches_log;
    // Consent to send this one report is the person's own, like the toggle.
    [Access::NO_HELP, network] "前回終了できなかった記録を送る・捨てる" crate::usage::usage_send_previous_hang;
    // The log can carry a room ID and other participants' identifiers,
    // which a helper may not read (see the fixed "できない操作" text below).
    [Access::NO_HELP] "問題の報告として送る診断ログの見本を読む" crate::report_problem::report_problem_preview;
    [Access::NO_HELP, network] "問題を報告する（診断ログとコメントを送る）" crate::report_problem::report_problem_send;

    // The screen's own answer to a call a portal started (see `webview`).
    [Access::SCREEN_ONLY] "遠隔の呼び出しの結果を返す" crate::rpc::rpc_settle;
}

/// Every method in the table, app commands first.
pub fn all_methods() -> impl Iterator<Item = &'static Method> {
    APP_METHODS
        .iter()
        .chain(super::native_groups().iter().flat_map(|group| group.iter()))
}

/// The row for `name`, if there is one.
pub fn find(name: &str) -> Option<&'static Method> {
    all_methods().find(|method| method.name == name)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The public document lists what a person who is helping may do, from
    /// this table. Regenerate with `JAMJAM_UPDATE_REMOTE_PERMISSIONS=1 cargo test -p jamuru-app rpc::spec`.
    const DOC_PATH: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../docs/remote-permissions.md");

    const HEAD: &str = "<!-- このドキュメントは src-tauri/src/rpc/spec.rs の表から作る。直すときは表を直して再生成する -->

# 手伝いで相手に何をされうるか

設定の手伝いで、手伝う人が手伝われる人のアプリに対してできる操作の一覧。

手伝いは、手伝われる人が相手を選んで依頼し、依頼された人が「手伝う」と答えると始まる。始まったあとは、手伝う人の手元に相手のアプリと同じ画面が
別のウィンドウで開き、そこでの操作が相手のアプリに届く。1 つ 1 つの操作は聞かれない。かわりに、届いた操作を相手のアプリが
1 件ずつ、この表で判定する。表に無い操作は呼べない。手伝いは、手伝われる人がいつでも止められる。止める・どちらかが退室する・
接続が切れるのどれかで終わり、アプリを起動し直しても続かない。

手伝いのあいだ、手伝われる人の画面には、手伝っている人の名前と「止める」、何もされないまま手伝いが終わるまでの残り時間が出続ける。
ルームのチャットには、手伝いの開始と終了、音声の設定の変更が記録される（ミュートや音量の変更は記録されない）。
手伝う人がマイクのミュートを解除することは止めない。かわりに、手伝われる人の画面にすぐ知らせ、手伝いの記録（手伝われる人だけが見られる
別のウィンドウ）に時刻つきで残す。手伝いが終わると、変わった設定の名前を示し、1 回で手伝いの前に戻せる。手伝う人が何も変えないまま
30 分たつと、手伝いは自動で終わる。

手伝う人には、次のものは渡らない。

- 音声デバイスの ID（デバイスは名前で見え、手伝いのあいだだけの仮の名前で選ぶ）
- 操作が失敗したときのエラーの文面（音声の設定が変えられなかったときは、デバイスが無い・値が使えない・保存できない、のどれかだけが伝わる）
- ほかの参加者のネットワークアドレス

## できる操作

";
    const MIDDLE: &str = "
## できない操作

チャットの送信・リアクション、退室とルームの移動、接続先と利用状況の送信の設定、
ウィンドウの操作、ほかの人への手伝いの依頼は、手伝う人にはできない。診断ログや画面を読み書きする操作は、
この手伝いには無い。

";

    /// Methods that only the app's own screens use to reach one another, which
    /// say nothing about what a helper may do to the person helped.
    const INTERNAL: [&str; 9] = [
        "rpc_settle",
        "help_call",
        "help_window_info",
        "help_record_get",
        "help_undo",
        "help_record_dismiss",
        "help_log_window_open",
        "help_stop_request",
        "help_presence_publish",
    ];

    fn help_permissions_doc() -> String {
        let mut allowed = String::new();
        let mut refused = String::new();
        for method in APP_METHODS.iter().filter(|m| !INTERNAL.contains(&m.name)) {
            let line = format!("| `{}` | {} |\n", method.name, method.summary);
            if method.access.allows(Portal::Help) {
                allowed.push_str(&line);
            } else {
                refused.push_str(&line);
            }
        }
        format!(
            "{HEAD}| 操作 | 内容 |\n|------|------|\n{allowed}{MIDDLE}| 操作 | 内容 |\n|------|------|\n{refused}"
        )
    }

    /// The whole table, one column per portal that is not a test harness, for
    /// the maintainers' own reference. It is written where
    /// `JAMJAM_PERMISSION_TABLE_OUT` points; it is not a committed document.
    #[test]
    #[ignore = "writes the whole table where JAMJAM_PERMISSION_TABLE_OUT points"]
    fn write_the_whole_permission_table() {
        let out = std::env::var_os("JAMJAM_PERMISSION_TABLE_OUT")
            .expect("JAMJAM_PERMISSION_TABLE_OUT names the file to write");
        let mark = |method: &Method, portal| {
            if method.access.allows(portal) {
                "○"
            } else {
                "×"
            }
        };
        let mut table = String::new();
        for (heading, kind) in [
            ("アプリの操作", Kind::App),
            ("画面の操作・情報の取得・端末の操作", Kind::Native),
        ] {
            table.push_str(&format!(
                "\n## {heading}\n\n| 操作 | 内容 | 利用者本人 | デバッグモード | 設定の手伝い |\n|---|---|:-:|:-:|:-:|\n"
            ));
            for method in all_methods().filter(|m| m.kind == kind) {
                table.push_str(&format!(
                    "| `{}` | {} | {} | {} | {} |\n",
                    method.name,
                    method.summary,
                    mark(method, Portal::Screen),
                    mark(method, Portal::Debug),
                    mark(method, Portal::Help),
                ));
            }
        }
        std::fs::write(out, table).unwrap();
    }

    /// Every `.rs` file under `dir`, with its text.
    fn sources_under(dir: &std::path::Path, found: &mut Vec<(std::path::PathBuf, String)>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                sources_under(&path, found);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                let text = std::fs::read_to_string(&path).unwrap();
                found.push((path, text));
            }
        }
    }

    /// The text of the top-level function `name` (from its `fn` to the closing
    /// brace in the first column), looked up in every source file.
    fn body_of(name: &str) -> String {
        let mut files = Vec::new();
        sources_under(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
            &mut files,
        );
        let mut found = Vec::new();
        for (_, text) in &files {
            for opener in [format!("fn {name}("), format!("fn {name}<")] {
                for (at, _) in text.match_indices(&opener) {
                    let line_start = text[..at].rfind('\n').map_or(0, |i| i + 1);
                    let before = &text[line_start..at];
                    // A top-level item: nothing but `pub`, `pub(crate)` and `async` before `fn`.
                    if before.starts_with(' ') || before.starts_with('\t') {
                        continue;
                    }
                    let end = text[at..].find("\n}\n").map_or(text.len(), |i| at + i);
                    found.push(text[at..end].to_string());
                }
            }
        }
        assert_eq!(
            found.len(),
            1,
            "the function `{name}` named by the table was found {} times in src/",
            found.len()
        );
        found.remove(0)
    }

    /// The functions a network command may call to get through the gate; each
    /// one is itself checked to call `require_accepted`.
    const GATE_HELPERS: [&str; 5] = [
        "connect_on_request",
        "leave_on_request",
        "signaling_client",
        "send_previous_hang",
        "send_report",
    ];

    #[test]
    fn a_command_that_starts_talking_to_the_network_refuses_before_the_terms() {
        let marked: Vec<&Method> = all_methods().filter(|m| m.network).collect();
        assert!(
            marked.len() >= 12,
            "the table marks only {} commands as talking to the network",
            marked.len()
        );
        for method in marked {
            let function = method.name.rsplit('.').next().unwrap();
            let body = body_of(function);
            let gated = body.contains("require_accepted(")
                || GATE_HELPERS
                    .iter()
                    .any(|helper| body.contains(&format!("{helper}(")));
            assert!(
                gated,
                "`{}` is marked as talking to the network but does not pass the terms-of-use gate \
                 (`terms::require_accepted`) at its start",
                method.name
            );
        }
    }

    #[test]
    fn a_gate_helper_calls_require_accepted() {
        for helper in GATE_HELPERS {
            assert!(
                body_of(helper).contains("require_accepted("),
                "`{helper}` is a gate helper but does not call `terms::require_accepted`"
            );
        }
    }

    #[test]
    fn a_method_has_one_row() {
        let mut names: Vec<&str> = all_methods().map(|m| m.name).collect();
        let total = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(
            names.len(),
            total,
            "a method name appears twice in the table"
        );
    }

    /// The methods that read or drive the screen and the app's internals are
    /// for testing and debugging only: neither the person's own screen nor a
    /// person helping may call them.
    #[test]
    fn a_tool_method_is_never_open_to_the_screen_or_to_a_helper() {
        for method in all_methods().filter(|m| m.kind == Kind::Native) {
            assert!(
                method.name.starts_with("ui.") || method.name.starts_with("debug."),
                "{} is native but is not a ui.* or debug.* method",
                method.name
            );
            assert!(
                !method.access.allows(Portal::Help),
                "{} is open to a helper",
                method.name
            );
            assert!(
                !method.access.allows(Portal::Screen),
                "{} is open to the screen, which has no use for it",
                method.name
            );
        }
    }

    /// What a helper is not trusted with: speaking for the
    /// person, leaving or moving them, and changing where the app connects or
    /// what it sends.
    #[test]
    fn a_helper_may_not_speak_move_or_redirect_the_person() {
        for name in [
            "signaling_send_chat",
            "signaling_add_reaction",
            "signaling_remove_reaction",
            "signaling_toggle_reaction",
            "chat_open_link",
            "session_leave",
            "session_connect",
            "session_join",
            "session_create",
            "session_reconnect",
            "config_set_ask_name_on_entry",
            "config_set_voice_priority",
            "config_set_open_router_port",
            "config_set_server_url",
            "config_set_usage_reporting",
            "settings_help_ask",
            "settings_help_answer",
            "settings_help_begin",
            "settings_help_stop",
            "help_call",
            "help_window_info",
            "help_record_get",
            "help_undo",
            "help_record_dismiss",
            "help_log_window_open",
            "help_stop_request",
            "help_presence_publish",
            "window_open_settings",
            "log_open_dir",
            "rpc_settle",
        ] {
            let method = find(name).unwrap_or_else(|| panic!("{} is not in the table", name));
            assert!(
                !method.access.allows(Portal::Help),
                "{} is open to a helper",
                name
            );
        }
    }

    /// The whole of what a helper may call, listed here so that a method
    /// added to the table with more access than it should have is caught by this
    /// list rather than by nobody. Adding to it is a decision to give every
    /// helper that power over every person they help.
    #[test]
    fn a_helper_may_neither_look_for_an_update_nor_install_one() {
        for name in ["update_status", "update_check", "update_install"] {
            let method = find(name).unwrap_or_else(|| panic!("{} has no row", name));
            assert!(
                !method.access.allows(Portal::Help),
                "{} is open to a helper",
                name
            );
        }
    }

    /// Installing restarts the app, so only the person's own screen asks.
    #[test]
    fn only_the_apps_own_screen_may_install_an_update() {
        let method = find("update_install").unwrap();
        assert!(method.access.allows(Portal::Screen));
        for portal in [Portal::Loopback, Portal::Debug, Portal::Help] {
            assert!(!method.access.allows(portal), "{:?} may install", portal);
        }
    }

    /// The main screen saying it is up keeps a version just installed, and
    /// the update before the app opens is the person's own.
    #[test]
    fn only_the_apps_own_screen_may_say_it_is_up_or_skip_the_update_before_it_opens() {
        for name in [
            "update_app_ready",
            "update_startup_progress",
            "update_startup_skip",
        ] {
            let method = find(name).unwrap_or_else(|| panic!("{} has no row", name));
            assert!(method.access.allows(Portal::Screen), "{}", name);
            for portal in [Portal::Loopback, Portal::Debug, Portal::Help] {
                assert!(
                    !method.access.allows(portal),
                    "{:?} may call {}",
                    portal,
                    name
                );
            }
        }
    }

    #[test]
    fn only_the_apps_own_screen_may_agree_to_the_terms() {
        let method = find("terms_accept").unwrap();
        assert!(method.access.allows(Portal::Screen));
        for portal in [Portal::Loopback, Portal::Debug, Portal::Help] {
            assert!(!method.access.allows(portal), "{:?} may agree", portal);
        }
    }

    #[test]
    fn a_helper_may_call_exactly_these_methods() {
        let mut open: Vec<&str> = all_methods()
            .filter(|m| m.access.allows(Portal::Help))
            .map(|m| m.name)
            .collect();
        open.sort_unstable();
        let expected = [
            "config_get_language",
            "config_get_peer_name",
            "config_get_preset",
            "config_get_sample_rate",
            "config_get_transmit_channels",
            "config_list_presets",
            "config_set_language",
            "config_set_peer_name",
            "delay_measure_status",
            "diagnostics_check_zero_latency",
            "diagnostics_get_recommended_preset",
            "diagnostics_run_audio",
            "diagnostics_run_complete",
            "diagnostics_run_cpu",
            "diagnostics_run_network",
            "greet",
            "help_presence",
            "mixer_get",
            "mixer_set_local_pan",
            "mixer_set_local_volume",
            "mixer_set_peer_muted",
            "mixer_set_peer_pan",
            "mixer_set_peer_volume",
            "session_get",
            "settings_change",
            "settings_get",
            "signaling_get_chat_messages",
            "streaming_get_input_level",
            "streaming_get_master_volume",
            "streaming_get_mute",
            "streaming_set_master_volume",
            "streaming_set_monitoring",
            "streaming_set_mute",
            "streaming_status",
            "usage_preview",
            "usage_previous_hang",
            "usage_previous_hang_attaches_log",
        ];
        assert_eq!(open, expected);
    }

    /// Muting and the audio settings are what a helper is there to do.
    #[test]
    fn a_helper_may_mute_and_change_the_audio_settings() {
        for name in [
            "streaming_set_mute",
            "settings_get",
            "settings_change",
            "streaming_status",
        ] {
            assert!(
                find(name).unwrap().access.allows(Portal::Help),
                "{} is not open to a helper",
                name
            );
        }
    }

    /// Only the app's own screen reports how a call settled.
    #[test]
    fn only_the_screen_may_report_how_a_call_settled() {
        let access = find("rpc_settle").unwrap().access;
        assert!(access.allows(Portal::Screen));
        for portal in [Portal::Loopback, Portal::Debug, Portal::Help] {
            assert!(!access.allows(portal), "{:?} may call rpc_settle", portal);
        }
    }

    #[test]
    fn the_public_document_lists_what_the_permission_table_lets_a_helper_do() {
        let generated = help_permissions_doc();
        if std::env::var_os("JAMJAM_UPDATE_REMOTE_PERMISSIONS").is_some() {
            std::fs::write(DOC_PATH, &generated).unwrap();
        }
        let committed = std::fs::read_to_string(DOC_PATH).unwrap_or_default();
        assert_eq!(
            committed, generated,
            "docs/remote-permissions.md is out of date; regenerate it with \
             JAMJAM_UPDATE_REMOTE_PERMISSIONS=1"
        );
    }

    #[test]
    fn the_commands_tauri_routes_are_the_ones_the_table_declares_and_no_other_list() {
        let mut files = Vec::new();
        sources_under(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
            &mut files,
        );
        let mut registrations: Vec<&str> = files
            .iter()
            .flat_map(|(_, source)| source.lines())
            .map(str::trim)
            .filter(|line| {
                line.starts_with(".invoke_handler(") || line.starts_with("tauri::generate_handler!")
            })
            .collect();
        registrations.sort_unstable();

        assert_eq!(
            registrations,
            [
                ".invoke_handler(rpc::spec::invoke_handler())",
                "tauri::generate_handler![ $( $($seg)::+ ),* ]",
            ]
        );
    }
}
