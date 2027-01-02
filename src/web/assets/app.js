"use strict";

const TEXTS = {
  ja: {
    subtitle: "機器の操作",
    codeTitle: "接続コードを入力",
    codeHelp: "機器が起動したときに表示する 8 文字のコードです。",
    codeLabel: "接続コード",
    codeOpen: "開く",
    codeWrong: "接続コードが違います。",
    tooSoon: "少し待ってから、もう一度開いてください。",
    termsTitle: "はじめに",
    ipNotice: "ルームに入ると、同じルームの人にこの機器の IP アドレスが見えます。",
    japaneseOnly: "利用規約は日本語のみです。本サービスは日本国内の利用者を対象としています。",
    agree: "利用規約を読み、同意します。",
    adult: "18 歳以上です。18 歳未満のときは、親権者の同意を得ています。",
    start: "同意して始める",
    decline: "同意できないときは、このページを閉じてください。同意するまで、機器はサーバーへ何も送りません。",
    enterTitle: "ルームに入る",
    nameLabel: "表示名",
    inviteLabel: "招待コード",
    join: "参加",
    create: "ルームを作成",
    joining: "接続中...",
    creating: "ルームを作成中...",
    leaving: "退室処理中...",
    soundTitle: "音の設定",
    inputDevice: "入力デバイス",
    outputDevice: "出力デバイス",
    preset: "プリセット",
    systemDefault: "システムの既定",
    presetNames: {
      "zero-latency": "ゼロレイテンシー",
      "ultra-low-latency": "超低遅延",
      balanced: "バランス",
      "high-quality": "高音質",
    },
    keepsSending: "このページを閉じても、機器は音を送り続けます。終わるときは「退室する」を押してください。",
    participants: "参加者",
    nobody: "ほかの参加者はまだいません。",
    link: { connecting: "つないでいます", heard: "接続中", silent: "音が届いていません", lost: "切断されました" },
    roundtrip: (ms) => `往復の遅延 ${ms} ms`,
    volumeOf: (name) => `${name} の音量`,
    myself: "自分の音",
    mutedNote: "ミュート中です。相手に音は届きません。",
    inputLevel: "入力の大きさ",
    inputVolume: "入力音量（相手に届く音）",
    outputVolume: "マスター音量（聞こえる音）",
    monitor: "モニタリング（自分の音を遅延なしで聞く）",
    mute: "ミュート",
    unmute: "ミュート解除",
    leave: "退室する",
    reconnect: "もう一度接続する",
    alone: (time) => `ほかに誰もいません。あと ${time} で退室します。`,
    leftAlone: "ひとりのまま 10 分たったので、自動で退室しました。",
    replaced: "同じ端末の別の jamuru がルームに参加したため、退室しました。",
    reconnecting: "サーバーとの接続が切れました。つなぎ直しています。",
    reconnectFailed: "サーバーにつながりません。音声は、つながっている相手には届き続けます。",
    removed: "ルームから外れました。「退室する」を押してから、入り直してください。",
    noDevice: "音声の機器に問題があります。機器をつなぎ直して、入り直してください。",
    unreachable: "機器につながりません。",
    unreachableInRoom: "機器につながりません。ルームに入ったままなら、機器は音を送り続けています。",
    failed: (message) => `できませんでした: ${message}`,
    busy: "機器がほかの操作をしています。",
    refusal: {
      room_not_found: "ルームが見つかりません。招待コードを確認してください。",
      invalid_password: "パスワードのかかったルームには、この機器から入れません。",
      room_full: "ルームが満員です。",
      server_busy: "サーバーが混み合っています。しばらくしてから、もう一度試してください。",
      rate_limited: "今日の利用が上限に達しました。このネットワークからは、明日もう一度試してください。",
      update_required: "この機器の jamuru が古く、サーバーに接続できません。最新版に更新してください。",
      invalid_message: "サーバーが、この機器の送った内容を受け取れませんでした。最新版に更新してください。",
    },
    cannotReconnect: {
      room_not_found: "ルームがなくなったため、つなぎ直せません。退室して、ルームを作り直してください。",
      update_required: "この機器の jamuru が古く、つなぎ直せません。退室して、最新版に更新してください。",
      invalid_message: "この機器の jamuru が古く、つなぎ直せません。退室して、最新版に更新してください。",
    },
    mismatch: {
      they_must_update: "相手のバージョンが古く、音声をやり取りできません",
      you_must_update: "この機器の jamuru が古く、音声をやり取りできません",
    },
  },
  en: {
    subtitle: "Box controls",
    codeTitle: "Enter the access code",
    codeHelp: "The 8 characters the box shows when it starts.",
    codeLabel: "Access code",
    codeOpen: "Open",
    codeWrong: "That access code is not right.",
    tooSoon: "Wait a moment, then try again.",
    termsTitle: "Before you start",
    ipNotice: "When the box joins a room, the other people in the room can see its IP address.",
    japaneseOnly: "The Terms of Use are available in Japanese only. This service is intended for users in Japan.",
    agree: "I have read the Terms of Use and agree to them.",
    adult: "I am 18 or older. If I am under 18, I have my parent or guardian’s consent.",
    start: "Agree and start",
    decline: "If you do not agree, close this page. The box sends nothing to the server until you agree.",
    enterTitle: "Enter a room",
    nameLabel: "Your name",
    inviteLabel: "Invite code",
    join: "Join",
    create: "Create Room",
    joining: "Connecting...",
    creating: "Creating room...",
    leaving: "Leaving...",
    soundTitle: "Sound",
    inputDevice: "Input Device",
    outputDevice: "Output Device",
    preset: "Preset",
    systemDefault: "System default",
    presetNames: {
      "zero-latency": "Zero Latency",
      "ultra-low-latency": "Ultra Low Latency",
      balanced: "Balanced",
      "high-quality": "High Quality",
    },
    keepsSending: "The box keeps sending sound after you close this page. Press Leave when you are done.",
    participants: "Participants",
    nobody: "Nobody else is here yet.",
    link: { connecting: "Connecting", heard: "Connected", silent: "No sound arriving", lost: "Disconnected" },
    roundtrip: (ms) => `Round trip ${ms} ms`,
    volumeOf: (name) => `Volume of ${name}`,
    myself: "Your sound",
    mutedNote: "Muted. The others cannot hear you.",
    inputLevel: "Input level",
    inputVolume: "Input volume (what others hear)",
    outputVolume: "Master volume (what you hear)",
    monitor: "Monitor (hear yourself without delay)",
    mute: "Mute",
    unmute: "Unmute",
    leave: "Leave",
    reconnect: "Reconnect",
    alone: (time) => `Nobody else is here. Leaving in ${time}.`,
    leftAlone: "The box left the room after 10 minutes alone.",
    replaced: "Another jamuru on this device joined the room, so the box left it.",
    reconnecting: "Lost the connection to the server. Reconnecting.",
    reconnectFailed: "Cannot reach the server. Sound still goes to the people already connected.",
    removed: "The box is no longer in the room. Press Leave, then enter again.",
    noDevice: "There is a problem with an audio device. Reconnect it and enter again.",
    unreachable: "Cannot reach the box.",
    unreachableInRoom: "Cannot reach the box. If it is still in the room, it is still sending sound.",
    failed: (message) => `That did not work: ${message}`,
    busy: "The box is busy with another step.",
    refusal: {
      room_not_found: "Room not found. Check the invite code.",
      invalid_password: "The box cannot enter a room that has a password.",
      room_full: "The room is full.",
      server_busy: "The server is busy. Try again in a little while.",
      rate_limited: "Today's limit is reached. Try again from this network tomorrow.",
      update_required: "jamuru on the box is too old to connect to the server. Update to the latest version.",
      invalid_message: "The server could not accept what the box sent. Update to the latest version.",
    },
    cannotReconnect: {
      room_not_found: "The room no longer exists. Leave and create a new one.",
      update_required: "jamuru on the box is too old to reconnect. Leave, then update to the latest version.",
      invalid_message: "jamuru on the box is too old to reconnect. Leave, then update to the latest version.",
    },
    mismatch: {
      they_must_update: "Their version is too old, so you cannot hear each other",
      you_must_update: "jamuru on the box is too old, so you cannot hear each other",
    },
  },
};

const POLL_MS = 1000;
const HOLD_MS = 1500;
const REQUEST_TIMEOUT_MS = 20000;
const language = (navigator.language || "").startsWith("ja") ? "ja" : "en";
const text = TEXTS[language];
const $ = (id) => document.getElementById(id);

const held = new Map();
const rows = new Map();
let accessCode = "";
let view = "";
let wasInRoom = false;
let notice = "";

function store(key, value) {
  try {
    localStorage.setItem(key, value);
  } catch (error) {
    console.warn("Cannot keep a setting on this phone", error);
  }
}

function stored(key) {
  try {
    return localStorage.getItem(key) || "";
  } catch (error) {
    console.warn("Cannot read a setting on this phone", error);
    return "";
  }
}

async function call(path, body) {
  const response = await fetch(`/api/${path}`, {
    method: body === undefined ? "GET" : "POST",
    headers: { "X-Access-Code": accessCode },
    body: body === undefined ? undefined : JSON.stringify(body),
    signal: AbortSignal.timeout(REQUEST_TIMEOUT_MS),
  });
  const answer = await response.json();
  if (!response.ok) {
    const error = new Error(answer.message || answer.error);
    error.code = answer.error;
    throw error;
  }
  return answer;
}

function explain(error) {
  if (error.code === "code") return text.codeWrong;
  if (error.code === "too_soon") return text.tooSoon;
  if (error.code === "busy") return text.busy;
  if (error.code) return text.refusal[error.code] || text.failed(error.message);
  return wasInRoom ? text.unreachableInRoom : text.unreachable;
}

function showBanner(message) {
  $("banner").textContent = message;
  $("banner").hidden = !message;
}

async function act(path, body) {
  notice = "";
  showBanner("");
  try {
    await call(path, body);
  } catch (error) {
    notice = explain(error);
    showBanner(notice);
  }
  await refresh();
}

function show(next) {
  if (next === view) return;
  view = next;
  for (const name of ["code", "terms", "lobby", "room"]) {
    $(`view-${name}`).hidden = name !== next;
  }
  if (next === "terms") loadTerms();
  if (next === "lobby") loadSettings();
}

async function refresh() {
  let state;
  try {
    state = await call("state");
  } catch (error) {
    if (error.code === "code") {
      show("code");
      if (accessCode) showBanner(text.codeWrong);
    } else {
      showBanner(explain(error));
    }
    return;
  }
  wasInRoom = state.room !== null;
  showBanner(notice);
  if (!state.terms_accepted) {
    show("terms");
  } else if (state.room) {
    show("room");
    drawRoom(state);
  } else {
    show("lobby");
    drawLobby(state);
  }
}

async function poll() {
  if (!document.hidden && view !== "code") await refresh();
  setTimeout(poll, POLL_MS);
}

function drawLobby(state) {
  const busy = state.step !== null;
  $("left-alone").hidden = !state.left_alone;
  $("replaced").hidden = !state.replaced;
  $("join").disabled = busy;
  $("create").disabled = busy;
  $("join").textContent = state.step === "joining" ? text.joining : text.join;
  $("create").textContent = state.step === "creating" ? text.creating : text.create;
}

async function loadTerms() {
  try {
    const terms = await call("terms");
    $("accept").dataset.version = terms.version;
    drawTerms(terms.text);
  } catch (error) {
    showBanner(explain(error));
  }
}

function drawTerms(markdown) {
  const plain = (line) => line.replace(/\*\*/g, "").replace(/\[([^\]]+)\]\([^)]*\)/g, "$1");
  const blocks = markdown.split("\n").filter((line) => line.trim() && line.trim() !== "---");
  $("terms-text").replaceChildren(
    ...blocks.map((line) => {
      const heading = line.startsWith("#");
      const element = document.createElement(heading ? "h3" : "p");
      element.textContent = plain(line.replace(/^#+\s*/, "").replace(/^\s*- /, "・"));
      return element;
    }),
  );
}

function fillSelect(select, options, chosen) {
  select.replaceChildren(
    ...options.map(([value, label]) => new Option(label, value, false, value === chosen)),
  );
}

async function loadSettings() {
  try {
    const settings = await call("settings");
    const devices = (list) => [["default", text.systemDefault], ...list.map((d) => [d.id, d.name])];
    fillSelect($("input-device"), devices(settings.inputs), settings.input || "default");
    fillSelect($("output-device"), devices(settings.outputs), settings.output || "default");
    fillSelect(
      $("preset"),
      settings.presets.map((name) => [name, text.presetNames[name] || name]),
      settings.preset,
    );
  } catch (error) {
    showBanner(explain(error));
  }
}

function isHeld(element) {
  return Date.now() - (held.get(element) || 0) < HOLD_MS;
}

function setRange(input, output, value) {
  if (!isHeld(input)) input.value = value;
  output.textContent = `${input.value}%`;
}

function clock(seconds) {
  return `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, "0")}`;
}

function drawRoom(state) {
  const room = state.room;
  const leaving = state.step === "leaving";
  $("room-code").textContent = room.invite_code;
  $("alone").hidden = room.alone_seconds_left === null;
  if (room.alone_seconds_left !== null) $("alone").textContent = text.alone(clock(room.alone_seconds_left));
  const final = text.cannotReconnect[room.reconnect_refusal];
  const lost = !room.in_room
    ? text.removed
    : room.reconnect_failed
      ? final || text.reconnectFailed
      : room.reconnecting
        ? text.reconnecting
        : "";
  $("server-lost").textContent = lost;
  $("server-lost").hidden = !lost;
  $("reconnect").hidden = !room.reconnect_failed || Boolean(final);
  $("device-problem").textContent = text.noDevice;
  $("device-problem").hidden = !room.audio_stopped && room.device_problems.length === 0;

  drawParticipants(room.participants);

  $("level").style.width = `${Math.min(room.input_level, 100)}%`;
  $("level").parentElement.setAttribute("aria-valuenow", room.input_level);
  setRange($("input-volume"), $("input-volume-value"), room.input_volume);
  setRange($("output-volume"), $("output-volume-value"), room.output_volume);
  if (!isHeld($("monitor"))) $("monitor").checked = room.monitoring;
  $("mute").textContent = room.muted ? text.unmute : text.mute;
  $("mute").setAttribute("aria-pressed", String(room.muted));
  $("muted-note").hidden = !room.muted;
  $("level").parentElement.dataset.muted = String(room.muted);
  $("leave").textContent = leaving ? text.leaving : text.leave;
  $("leave").disabled = leaving;
}

function participantRow(participant) {
  const item = document.createElement("li");
  const name = document.createElement("strong");
  const state = document.createElement("span");
  const label = document.createElement("label");
  const caption = document.createElement("span");
  const output = document.createElement("output");
  const range = document.createElement("input");
  state.className = "state";
  range.type = "range";
  range.min = "0";
  range.max = "200";
  range.step = "5";
  range.addEventListener("input", () => {
    held.set(range, Date.now());
    output.textContent = `${range.value}%`;
    send(range, "peer-volume", () => ({ id: participant.id, volume: Number(range.value) }));
  });
  label.append(caption, output, range);
  item.append(name, state, label);
  $("participant-list").append(item);
  return { item, name, state, label, caption, output, range };
}

function drawParticipants(participants) {
  const present = new Set(participants.map((participant) => participant.id));
  for (const [id, row] of rows) {
    if (!present.has(id)) {
      row.item.remove();
      rows.delete(id);
    }
  }
  for (const participant of participants) {
    if (!rows.has(participant.id)) rows.set(participant.id, participantRow(participant));
    const row = rows.get(participant.id);
    const delay = participant.roundtrip_ms === null ? "" : ` · ${text.roundtrip(Math.round(participant.roundtrip_ms))}`;
    row.name.textContent = participant.name;
    const mismatch = text.mismatch[participant.audio_mismatch];
    row.state.textContent = mismatch || `${text.link[participant.link]}${delay}`;
    row.state.dataset.link = mismatch ? "lost" : participant.link;
    row.label.hidden = Boolean(mismatch);
    row.caption.textContent = text.volumeOf(participant.name);
    setRange(row.range, row.output, participant.volume);
  }
  $("nobody").hidden = participants.length > 0;
}

const sending = new Map();

async function send(element, path, body) {
  if (sending.has(element)) {
    sending.set(element, body);
    return;
  }
  sending.set(element, null);
  try {
    await call(path, body());
  } catch (error) {
    notice = explain(error);
    showBanner(notice);
  }
  const next = sending.get(element);
  sending.delete(element);
  if (next) await send(element, path, next);
}

function useCode(code) {
  accessCode = code.trim();
  store("jamuru.code", accessCode);
}

function start() {
  document.documentElement.lang = language;
  for (const element of document.querySelectorAll("[data-text]")) {
    element.textContent = text[element.dataset.text];
  }
  for (const element of document.querySelectorAll("[data-label]")) {
    element.setAttribute("aria-label", text[element.dataset.label]);
  }

  const fromAddress = new URLSearchParams(location.hash.slice(1)).get("code");
  if (fromAddress) {
    useCode(fromAddress);
    history.replaceState(null, "", location.pathname);
  } else {
    accessCode = stored("jamuru.code");
  }
  $("name").value = stored("jamuru.name");

  $("view-code").addEventListener("submit", (event) => {
    event.preventDefault();
    useCode($("access-code").value);
    showBanner("");
    refresh();
  });

  const bothTicked = () => {
    $("accept").disabled = !($("agree").checked && $("adult").checked);
  };
  $("agree").addEventListener("change", bothTicked);
  $("adult").addEventListener("change", bothTicked);
  $("view-terms").addEventListener("submit", (event) => {
    event.preventDefault();
    act("terms", { version: Number($("accept").dataset.version) });
  });

  const enter = (path, body) => {
    store("jamuru.name", $("name").value);
    $("join").disabled = true;
    $("create").disabled = true;
    $(path === "join" ? "join" : "create").textContent = path === "join" ? text.joining : text.creating;
    act(path, body);
  };
  $("enter").addEventListener("submit", (event) => {
    event.preventDefault();
    if (!$("invite").value.trim()) {
      $("invite").focus();
      return;
    }
    enter("join", { name: $("name").value, code: $("invite").value });
  });
  $("create").addEventListener("click", () => {
    if ($("name").reportValidity()) enter("create", { name: $("name").value });
  });

  for (const [id, key] of [["input-device", "input"], ["output-device", "output"], ["preset", "preset"]]) {
    $(id).addEventListener("change", async () => {
      await act("settings", { [key]: $(id).value });
      await loadSettings();
    });
  }

  for (const [id, key] of [["input-volume", "input"], ["output-volume", "output"]]) {
    $(id).addEventListener("input", () => {
      held.set($(id), Date.now());
      $(`${id}-value`).textContent = `${$(id).value}%`;
      send($(id), "volume", () => ({ [key]: Number($(id).value) }));
    });
  }
  $("monitor").addEventListener("change", () => {
    held.set($("monitor"), Date.now());
    act("monitor", { on: $("monitor").checked });
  });
  $("mute").addEventListener("click", () => {
    act("mute", { on: $("mute").getAttribute("aria-pressed") !== "true" });
  });
  $("leave").addEventListener("click", () => {
    $("leave").disabled = true;
    $("leave").textContent = text.leaving;
    act("leave", {});
  });
  $("reconnect").addEventListener("click", () => act("reconnect", {}));
  document.addEventListener("visibilitychange", () => {
    if (!document.hidden && view !== "code") refresh();
  });

  refresh().then(poll);
}

start();
