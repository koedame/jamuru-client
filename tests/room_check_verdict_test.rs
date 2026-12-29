//! What the room check's verdict says when GitHub-hosted runners do not reach each other, and how the
//! runners ask GitHub for what the others published.
//!
//! The logic lives in `scripts/room-check.py`; `summary` runs as the workflow's last job does, on result
//! files laid out as the runners write them, and `fetch_artifact` runs against a stand-in `gh`.

use std::path::PathBuf;
use std::process::Command;

/// Runs `body` in python with `room_check` (the script, loaded by path) and `script` (its path) in
/// scope, and returns what it prints.
fn python(body: &str) -> String {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let script = root.join("scripts/room-check.py");
    let program = format!(
        "import importlib.util, json, os, subprocess, sys, tempfile, pathlib, stat, zipfile\n\
         script = {script:?}\n\
         spec = importlib.util.spec_from_file_location('room_check', script)\n\
         room_check = importlib.util.module_from_spec(spec)\n\
         spec.loader.exec_module(room_check)\n\
         {body}"
    );
    let output = Command::new("python3")
        .arg("-c")
        .arg(program)
        .output()
        .expect("python3 is needed to run scripts/room-check.py");
    assert!(
        output.status.success(),
        "python failed:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_string()
}

/// Four participants, two on each of two runners. `udp_between` is what the app-free UDP check found
/// between the runners ("open" or "lost"), and `across` the share of a turn the other runner's
/// participants were heard in.
fn verdict(udp_between: &str, across: f64) -> String {
    verdict_on("linux", udp_between, across)
}

/// The same as `verdict`, with every runner of the system `os`.
fn verdict_on(os: &str, udp_between: &str, across: f64) -> String {
    python(&format!(
        r#"
os, udp_between, across = {os:?}, {udp_between:?}, {across}
folder = pathlib.Path(tempfile.mkdtemp())
flows = 16
def udp(other):
    came = flows if udp_between == 'open' else 0
    return {{'checked': True, 'peers': {{str(other): {{'flows': flows, 'flows_received': came, 'during_flows_received': came}}}}}}
for index in range(4):
    runner = index // 2
    heard = {{str(other): (1.0 if other // 2 == runner else across) for other in range(4) if other != index}}
    result = {{
        'id': index, 'runner': runner, 'os': os, 'offset': 0.0,
        'heard': heard, 'level': {{k: 0.3 for k in heard}}, 'leak': {{k: 0.0 for k in heard}},
        'links': [], 'elapsed_seconds': 100.0, 'cpu_seconds': 10.0, 'max_rss_mb': 40.0,
        'runner_facts': {{'udp': udp(1 - runner)}},
    }}
    (folder / f'p{{index:02d}}.json').write_text(json.dumps(result))
done = subprocess.run([sys.executable, script, 'summary', '--results', str(folder), '--total', '4'], capture_output=True, text=True)
verdict_line = [line for line in done.stdout.splitlines() if line.split(':')[0] in ('PASS', 'FAIL', 'NOT MEASURED')][0]
print(json.dumps({{'rc': done.returncode, 'verdict': verdict_line.split(':')[0]}}))
"#
    ))
}

#[test]
fn runners_that_lost_udp_between_them_even_without_the_app_are_not_measured_and_not_failed() {
    assert_eq!(
        verdict("lost", 0.0),
        r#"{"rc": 0, "verdict": "NOT MEASURED"}"#
    );
}

#[test]
fn runners_that_reach_each_other_without_the_app_but_not_with_it_fail() {
    assert_eq!(verdict("open", 0.0), r#"{"rc": 1, "verdict": "FAIL"}"#);
}

#[test]
fn two_macos_runners_that_lost_udp_but_did_not_hear_each_other_fail_and_are_not_put_down_to_the_environment(
) {
    assert_eq!(
        verdict_on("macos", "lost", 0.0),
        r#"{"rc": 1, "verdict": "FAIL"}"#
    );
}

#[test]
fn two_macos_runners_that_lost_udp_but_heard_each_other_pass() {
    assert_eq!(
        verdict_on("macos", "lost", 1.0),
        r#"{"rc": 0, "verdict": "PASS"}"#
    );
}

#[test]
fn runners_that_reach_each_other_and_are_heard_pass() {
    assert_eq!(verdict("open", 1.0), r#"{"rc": 0, "verdict": "PASS"}"#);
}

/// Six participants, two on each of three runners; the runners listed in `present` wrote their results.
/// `jobs` is what GitHub's list of the run's jobs holds (as JSON) and `across` the share of a turn heard
/// between the runners that are present. Returns the exit code and the verdict word.
fn with_jobs(present: &[usize], jobs: &str, across: f64) -> String {
    python(&format!(
        r#"
present, across = {present:?}, {across}
folder = pathlib.Path(tempfile.mkdtemp())
flows = 16
for index in range(6):
    runner = index // 2
    if runner not in present:
        continue
    heard = {{str(other): (1.0 if other // 2 == runner else (across if other // 2 in present else 0.0)) for other in range(6) if other != index}}
    result = {{
        'id': index, 'runner': runner, 'os': 'linux', 'offset': 0.0,
        'heard': heard, 'level': {{k: 0.3 for k in heard}}, 'leak': {{k: 0.0 for k in heard}},
        'links': [], 'elapsed_seconds': 100.0, 'cpu_seconds': 10.0, 'max_rss_mb': 40.0,
        'runner_facts': {{'udp': {{'checked': True, 'peers': {{str(o): {{'flows': flows, 'flows_received': flows, 'during_flows_received': flows}} for o in range(3) if o != runner}}}}}},
    }}
    (folder / f'p{{index:02d}}.json').write_text(json.dumps(result))
(folder / 'jobs.json').write_text({jobs:?})
done = subprocess.run([sys.executable, script, 'summary', '--results', str(folder), '--total', '6',
                       '--layout', '2,2,2', '--jobs', str(folder / 'jobs.json')], capture_output=True, text=True)
verdict_line = [line for line in done.stdout.splitlines() if line.split(':')[0] in ('PASS', 'FAIL', 'NOT MEASURED')][0]
print(json.dumps({{'rc': done.returncode, 'verdict': verdict_line.split(':')[0]}}))
"#
    ))
}

const RUNNER_2_NEVER_GOT_A_MACHINE: &str = r#"{"jobs": [
  {"name": "Runner 0 (linux)", "conclusion": "success", "runner_name": "GitHub Actions 1", "steps": [{}]},
  {"name": "Runner 1 (windows)", "conclusion": "success", "runner_name": "GitHub Actions 2", "steps": [{}]},
  {"name": "Runner 2 (macos)", "conclusion": "cancelled", "runner_name": "", "steps": []}]}"#;

#[test]
fn a_runner_that_github_never_gave_a_machine_is_not_measured_and_the_others_pass() {
    // Runner 2's participants never entered, so the others cannot have heard them: that is GitHub's, not the app's.
    assert_eq!(
        with_jobs(&[0, 1], RUNNER_2_NEVER_GOT_A_MACHINE, 1.0),
        r#"{"rc": 0, "verdict": "PASS"}"#
    );
}

#[test]
fn a_runner_that_never_got_a_machine_does_not_hide_a_failure_between_the_runners_that_did() {
    assert_eq!(
        with_jobs(&[0, 1], RUNNER_2_NEVER_GOT_A_MACHINE, 0.0),
        r#"{"rc": 1, "verdict": "FAIL"}"#
    );
}

#[test]
fn a_runner_with_no_results_but_no_sign_that_github_withheld_its_machine_fails() {
    // The job list is empty (or could not be had), or the job started (it has steps): the missing runner is a failure.
    assert_eq!(
        with_jobs(&[0, 1], "{}", 1.0),
        r#"{"rc": 1, "verdict": "FAIL"}"#
    );
    let started = r#"{"jobs": [{"name": "Runner 2 (macos)", "conclusion": "cancelled", "runner_name": "GitHub Actions 3", "steps": [{}]}]}"#;
    assert_eq!(
        with_jobs(&[0, 1], started, 1.0),
        r#"{"rc": 1, "verdict": "FAIL"}"#
    );
}

#[test]
fn a_build_that_never_got_a_machine_leaves_nothing_measured_and_the_run_stays_red() {
    // No room job started, so there is no result at all: not the app's failure, but no pass that could stand for the commit.
    let build = r#"{"jobs": [{"name": "Build jamuru (macos)", "conclusion": "cancelled", "runner_name": "", "steps": []}]}"#;
    assert_eq!(
        with_jobs(&[], build, 1.0),
        r#"{"rc": 1, "verdict": "NOT MEASURED"}"#
    );
}

#[test]
fn only_one_runner_left_by_a_machine_that_never_came_is_not_a_pass_between_runners() {
    let two_gone = r#"{"jobs": [
      {"name": "Runner 1 (windows)", "conclusion": "cancelled", "runner_name": "", "steps": []},
      {"name": "Runner 2 (macos)", "conclusion": "cancelled", "runner_name": "", "steps": []}]}"#;
    assert_eq!(
        with_jobs(&[0], two_gone, 1.0),
        r#"{"rc": 1, "verdict": "NOT MEASURED"}"#
    );
}

/// Runs `fetch_artifact` for `room-start-1` against a `gh` that answers as GitHub does, and prints
/// what each call to it was and what `fetch_artifact` returned. `answers` is the shell of the stand-in
/// for a call that lists the artifacts, with `$TAGGED` set when the call carries a tag of an answer.
fn fetching(answers: &str, asks: usize) -> String {
    python(&format!(
        r#"
folder = pathlib.Path(tempfile.mkdtemp())
with zipfile.ZipFile(folder / 'start.zip', 'w') as bundle:
    bundle.writestr('start.json', '{{"start_at": 1}}')
(folder / 'bin').mkdir()
gh = folder / 'bin' / 'gh'
gh.write_text('''#!/bin/sh
echo "$@" >> {{log}}
case "$*" in
  *artifacts/7/zip*) cat {{zip}} ;;
  *per_page=100*)
    TAGGED=
    case "$*" in *If-None-Match*) TAGGED=1 ;; esac
    {answers}
    ;;
esac
'''.replace('{{log}}', str(folder / 'calls')).replace('{{zip}}', str(folder / 'start.zip')))
gh.chmod(gh.stat().st_mode | stat.S_IEXEC)
os.environ.update({{'PATH': str(folder / 'bin') + os.pathsep + os.environ['PATH'],
                    'GITHUB_REPOSITORY': 'o/r', 'GITHUB_RUN_ID': '9'}})
room_check.ARTIFACT_LIST_REUSE_SECONDS = 0
found = [room_check.fetch_artifact(folder / 'work', 'room-start-1', 'start.json', 0) for _ in range({asks})]
calls = (folder / 'calls').read_text().splitlines()
print(json.dumps({{'found': found, 'tagged': sum('If-None-Match' in call for call in calls),
                   'lists': sum('per_page=100' in call for call in calls), 'downloads': sum('/zip' in call for call in calls),
                   'why': room_check.why_not_fetched()}}))
"#
    ))
}

const LISTS_ONE_ARTIFACT: &str = r#"if [ -n "$TAGGED" ]; then printf 'HTTP/2.0 304 Not Modified\r\n\r\n'; exit 1; fi
    printf 'HTTP/2.0 200 OK\r\nEtag: W/"abc"\r\n\r\n{"artifacts":[{"name":"room-start-1","id":7}]}'"#;

#[test]
fn an_artifact_that_is_there_is_taken_and_a_list_asked_for_again_carries_the_tag_of_the_last() {
    // The second ask is answered "not modified" and costs nothing against GitHub's limit, yet the
    // artifact is still found (from the list kept) and downloaded again as asked.
    let found: serde_json::Value = serde_json::from_str(&fetching(LISTS_ONE_ARTIFACT, 2)).unwrap();
    assert_eq!(found["found"], serde_json::json!([true, true]));
    assert_eq!(found["lists"], 2);
    assert_eq!(found["tagged"], 1, "{found}");
    assert_eq!(found["why"], "");
}

#[test]
fn an_artifact_that_is_not_published_yet_is_not_found_and_nothing_is_downloaded() {
    let none = r#"if [ -n "$TAGGED" ]; then printf 'HTTP/2.0 304 Not Modified\r\n\r\n'; exit 1; fi
    printf 'HTTP/2.0 200 OK\r\nEtag: W/"abc"\r\n\r\n{"artifacts":[]}'"#;
    let found: serde_json::Value = serde_json::from_str(&fetching(none, 1)).unwrap();
    assert_eq!(found["found"], serde_json::json!([false]));
    assert_eq!(found["downloads"], 0);
    assert_eq!(found["why"], "");
}

#[test]
fn a_runner_that_gives_up_because_github_refused_says_what_github_said() {
    let refused = r#"printf 'HTTP/2.0 403 Forbidden\r\n\r\n'; echo 'gh: API rate limit exceeded for installation. (HTTP 403)' >&2; exit 1"#;
    let found: serde_json::Value = serde_json::from_str(&fetching(refused, 1)).unwrap();
    assert_eq!(found["found"], serde_json::json!([false]));
    assert!(
        found["why"]
            .as_str()
            .unwrap()
            .contains("API rate limit exceeded"),
        "{found}"
    );
}

/// Lets the host of a room of three runners, two participants each, wait for the others while the
/// third runner's participants never enter. `gh` is the shell of the stand-in that lists the run's
/// jobs. Returns whether the host gave up well before its longest wait, and whether it set the start.
fn host_waiting(gh: &str) -> serde_json::Value {
    let printed = python(&format!(
        r#"
import time
folder = pathlib.Path(tempfile.mkdtemp())
(folder / 'bin').mkdir()
stand_in = folder / 'bin' / 'gh'
stand_in.write_text({gh:?})
stand_in.chmod(stand_in.stat().st_mode | stat.S_IEXEC)
os.environ.update({{'PATH': str(folder / 'bin') + os.pathsep + os.environ['PATH'],
                    'GITHUB_REPOSITORY': 'o/r', 'GITHUB_RUN_ID': '9'}})
log = folder / 'work' / 'out' / (room_check.name_of(0) + '.log')
log.parent.mkdir(parents=True)
log.write_text(''.join(f'📥 {{room_check.name_of(index)}} joined the room\n' for index in (1, 2, 3)))
room_check.JOINED_WAIT_SECONDS = 8
room_check.ABSENT_ASK_SECONDS = 0
room_check.JOIN_SECONDS = 0
began = time.time()
room_check.wait_for_everyone(folder / 'work', [2, 2, 2])
print(json.dumps({{'early': time.time() - began < 5,
                   'started': room_check.start_file_of(folder / 'work').exists()}}))
"#
    ));
    serde_json::from_str(printed.lines().last().unwrap()).unwrap()
}

fn listing(third_runner: &str) -> String {
    format!("#!/bin/sh\nprintf '%s' '{{\"jobs\":[{third_runner}]}}'\n")
}

#[test]
fn when_github_gave_a_runner_no_machine_the_host_starts_without_waiting_for_it() {
    let gone =
        r#"{"name":"Runner 2 (macos)","conclusion":"cancelled","steps":[],"runner_name":""}"#;
    assert_eq!(
        host_waiting(&listing(gone)),
        serde_json::json!({"early": true, "started": true})
    );
}

#[test]
fn when_a_runner_is_still_waiting_for_its_machine_the_host_goes_on_waiting() {
    let queued = r#"{"name":"Runner 2 (macos)","conclusion":null,"steps":[],"runner_name":""}"#;
    assert_eq!(
        host_waiting(&listing(queued)),
        serde_json::json!({"early": false, "started": true})
    );
}

#[test]
fn when_the_list_of_jobs_cannot_be_read_the_host_waits_as_long_as_before() {
    assert_eq!(
        host_waiting("#!/bin/sh\necho 'HTTP 502' >&2\nexit 1\n"),
        serde_json::json!({"early": false, "started": true})
    );
}

const CLOCK_ON_TIME: &str = r#"{"offset_ms": 0, "error_ms": 5}"#;
const CLOCK_BEHIND_900_MS: &str = r#"{"offset_ms": -900, "error_ms": 5}"#;
const CLOCK_NOT_MEASURED: &str = r#"{"source": null, "error_ms": null}"#;

/// Two participants on different runners, each with the link facts it was given, run through the
/// summary; returns the lines it printed about their first packets. The first runner's clock is on
/// time, and the second's is `clock_of_1`.
fn first_packet_report(facts_of_0: &str, facts_of_1: &str, clock_of_1: &str) -> String {
    python(&format!(
        r#"
folder = pathlib.Path(tempfile.mkdtemp())
facts = [json.loads({facts_of_0:?}), json.loads({facts_of_1:?})]
clocks = [json.loads({CLOCK_ON_TIME:?}), json.loads({clock_of_1:?})]
for index in range(2):
    heard = {{str(1 - index): 0.0}}
    link = {{'peer': 1 - index, 'packets_received': 0, 'rtt_ms': None, 'loss': 0.0, 'played': 0, 'concealed': 0, 'late': 0, 'scope': 'unreached', 'route': 'public', 'route_reason': 'no_answer_public',
             'punch_tries': 0, 'candidates_lan': 0, 'candidates_public': 1, 'sent_to_other': 0}}
    link.update(facts[index])
    result = {{
        'id': index, 'runner': index, 'os': 'macos', 'offset': 0.0,
        'heard': heard, 'level': {{k: 0.0 for k in heard}}, 'leak': {{k: 0.0 for k in heard}},
        'links': [link], 'elapsed_seconds': 100.0, 'cpu_seconds': 10.0, 'max_rss_mb': 40.0,
        'runner_facts': {{'clock': clocks[index], 'clock_end': clocks[index]}},
    }}
    (folder / f'p{{index:02d}}.json').write_text(json.dumps(result))
done = subprocess.run([sys.executable, script, 'summary', '--results', str(folder), '--total', '2'], capture_output=True, text=True)
print(json.dumps([line.strip() for line in done.stdout.splitlines() if 'order of events' in line or 'first packet gap' in line]))
"#
    ))
}

#[test]
fn when_a_pair_was_not_heard_the_summary_puts_the_events_of_both_ends_in_one_order() {
    let report = first_packet_report(
        r#"{"started_unix_ms": 10000, "opener_unix_ms": 10010, "first_sent_unix_ms": 10400, "first_heard_unix_ms": null, "advertised_before_link": false}"#,
        r#"{"started_unix_ms": 9000, "opener_unix_ms": 9020, "first_sent_unix_ms": 11400, "first_heard_unix_ms": null, "advertised_before_link": true}"#,
        CLOCK_ON_TIME,
    );

    let lines: Vec<String> = serde_json::from_str(&report).unwrap();
    assert_eq!(lines.len(), 2, "{report}");
    let order = &lines[1];
    // Times count from the earlier end's check start; the end that told the room first is marked.
    assert!(
        order.contains("p01 check began +0, p01 told first +0, p01 NAT opened +20, p00 check began +1000, p00 NAT opened +1010, p00 first probe +1400, p01 first probe +2400"),
        "{order}"
    );
}

#[test]
fn when_the_app_did_not_tell_when_the_check_began_the_order_says_so() {
    let report = first_packet_report("{}", "{}", CLOCK_ON_TIME);

    let lines: Vec<String> = serde_json::from_str(&report).unwrap();
    assert!(
        lines[1].contains("not told by this app version"),
        "{report}"
    );
}

const FACTS_OF_0: &str =
    r#"{"started_unix_ms": 10000, "opener_unix_ms": 10001, "first_sent_unix_ms": 10401}"#;
const FACTS_OF_1: &str =
    r#"{"started_unix_ms": 9400, "opener_unix_ms": 9401, "first_sent_unix_ms": 11400}"#;

#[test]
fn when_the_two_clocks_differ_the_gap_and_the_order_are_corrected_by_them() {
    let report = first_packet_report(FACTS_OF_0, FACTS_OF_1, CLOCK_BEHIND_900_MS);

    let lines: Vec<String> = serde_json::from_str(&report).unwrap();
    assert!(
        lines[0].contains("first packet gap -1899 ms (within 10)"),
        "{report}"
    );
    assert!(
        lines[1].ends_with(
            "order of events: p00 check began +0, p00 NAT opened +1, p01 check began +300, \
             p01 NAT opened +301, p00 first probe +401, p01 first probe +2300"
        ),
        "{report}"
    );
}

#[test]
fn when_a_clock_was_not_measured_the_two_ends_are_not_put_in_one_order() {
    let report = first_packet_report(FACTS_OF_0, FACTS_OF_1, CLOCK_NOT_MEASURED);

    let lines: Vec<String> = serde_json::from_str(&report).unwrap();
    assert!(lines[0].contains("first packet gap unknown"), "{report}");
    assert!(
        lines[1].ends_with(
            "order of events: clocks not compared, each end from its own check start: \
             p00 check began +0, p00 NAT opened +1, p00 first probe +401; \
             p01 check began +0, p01 NAT opened +1, p01 first probe +2000"
        ),
        "{report}"
    );
}

#[test]
fn when_ntp_does_not_answer_a_runner_the_clock_is_taken_over_https() {
    let said = python(
        r#"
room_check.chrony_clock = lambda: None
room_check.sntp_clock = lambda: {'source': None, 'error_ms': None, 'failed': {'TimeoutError': 8}}
room_check.https_clock = lambda: {'source': 'https', 'offset_ms': -900.0, 'error_ms': 4.0}
print(room_check.probe_clock()['source'])
"#,
    );

    assert_eq!(said, "https");
}

#[test]
fn the_host_waits_for_the_start_at_least_as_long_as_its_own_steps_before_saying_it() {
    let found = python(
        "r = room_check\n\
         steps = r.HOST_STEPS_BEFORE_START_SECONDS\n\
         print(json.dumps({'enough': r.START_WAIT_SECONDS > steps, 'margin': r.START_WAIT_SECONDS - steps}))",
    );
    let found: serde_json::Value = serde_json::from_str(&found).unwrap();
    assert_eq!(found["enough"], true, "{found}");
    assert!(found["margin"].as_i64().unwrap() >= 120, "{found}");
}

#[test]
fn a_participant_that_is_never_told_when_the_turns_start_leaves_and_leaves_a_note_of_it() {
    let found = python(
        r#"
folder = pathlib.Path(tempfile.mkdtemp())
room_check.START_WAIT_SECONDS = 1
args = type('A', (), {
    'command': ['sh', '-c', 'read line'], 'start_file': str(folder / 'start.json'),
    'out': str(folder / 'p00'), 'index': 0, 'total': 2, 'slot': 3,
})()
room_check.supervise(args)
print(json.dumps({'gave_up': (folder / 'p00.gaveup').exists(), 'timed': (folder / 'p00.time').exists()}))
"#,
    );
    assert_eq!(found, r#"{"gave_up": true, "timed": true}"#);
}

#[test]
fn a_participant_that_left_before_the_turns_is_named_in_the_verdict_as_not_told_the_start() {
    let found = python(
        r#"
folder = pathlib.Path(tempfile.mkdtemp())
for index in range(2):
    other = str(1 - index)
    result = {
        'id': index, 'runner': index, 'os': 'linux', 'offset': 0.0,
        'heard': {other: 0.0}, 'level': {other: 0.0}, 'leak': {other: 0.0},
        'links': [], 'elapsed_seconds': 100.0, 'cpu_seconds': 10.0, 'max_rss_mb': 40.0,
        'runner_facts': {},
    }
    if index == 0:
        result['never_told_start'] = True
    (folder / f'p{index:02d}.json').write_text(json.dumps(result))
done = subprocess.run([sys.executable, script, 'summary', '--results', str(folder), '--total', '2'], capture_output=True, text=True)
print(json.dumps({'rc': done.returncode, 'named': 'p00 gave up waiting to be told when the turns start' in done.stdout}))
"#,
    );
    assert_eq!(found, r#"{"rc": 1, "named": true}"#);
}
