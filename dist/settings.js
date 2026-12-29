"use strict";

// The daemon owns every value. This page sends one change at a time and then
// shows what the daemon reports back; it never assumes that a change worked.

const GRACE_CHOICES = [10, 30, 60, 180, 300, 600, 1800];
const $ = (id) => document.getElementById(id);
const invoke = (cmd, args) => window.__TAURI_INTERNALS__.invoke(cmd, args);

let state = null;
let pending = null; // The change that waits for the daemon's answer.
let testing = false; // A test notification waits for the daemon's answer.
let testResult = null;
let recheck = 0;

function duration(secs) {
  if (secs % 3600 === 0) return `${secs / 3600}시간`;
  if (secs % 60 === 0) return `${secs / 60}분`;
  return `${secs}초`;
}

function time(unix) {
  const date = new Date(unix * 1000);
  const today = date.toDateString() === new Date().toDateString();
  const clock = { hour: "numeric", minute: "2-digit" };
  return today
    ? `오늘 ${date.toLocaleTimeString("ko-KR", clock)}`
    : date.toLocaleString("ko-KR", { month: "long", day: "numeric", ...clock });
}

// Text, button and progress for each update status.
function describeUpdate({ status, last_check, last_failed, check_message, check_reason, check_after }) {
  const wait = check_after * 1000 - Date.now();
  const check = { label: "업데이트 확인", command: "settings_check_update" };
  const install = { command: "settings_install_update", primary: true };
  switch (status.kind) {
    case "unavailable":
      return { text: "시험 실행에서는 업데이트를 확인하지 않습니다.", ...check, disabled: true };
    case "off":
      return { text: "아래에서 매일 확인을 켜면 업데이트를 확인할 수 있습니다.", ...check, disabled: true };
    case "checking":
      return { text: "새 버전을 확인하는 중입니다.", ...check, disabled: true };
    case "available":
      return {
        text: status.manual
          ? `새 버전 ${status.version}이 있습니다. 이 폴더에서는 직접 내려받아 설치해야 합니다.`
          : `새 버전 ${status.version}이 있습니다.`,
        ...install,
        label: status.manual ? "릴리스 페이지 열기" : "설치하고 다시 시작",
      };
    case "downloading":
      return {
        text: `${status.version} 내려받는 중입니다. ${status.percent}%`,
        ...install, label: "설치 중", disabled: true, percent: status.percent,
      };
    case "waiting":
      return { text: `${status.version} 내려받았습니다. Gmail 창을 닫으면 설치합니다.`, ...install, label: "설치 대기 중", disabled: true };
    case "installing":
      return { text: `${status.version} 설치하는 중입니다. 곧 다시 시작합니다.`, ...install, label: "설치 중", disabled: true };
    case "failed":
      return {
        text: `${status.version} 설치하지 못했습니다. ${status.message}`,
        reason: status.reason, manual: true, ...install, label: "다시 시도",
      };
  }
  let text = "아직 확인하지 않았습니다.";
  if (last_failed) {
    const why = check_message || "인터넷 연결을 살펴보고 잠시 뒤 다시 확인하세요.";
    text = wait > 60000
      ? `확인하지 못했습니다. ${time(check_after)} 이후에 다시 확인할 수 있습니다.`
      : `확인하지 못했습니다. ${why}`;
  } else if (last_check > 0) {
    text = `최신 버전입니다. 마지막 확인: ${time(last_check)}`;
  }
  return { text, ...check, disabled: wait > 0, wait, manual: last_failed, reason: last_failed && check_reason };
}

function setText(id, text) {
  // Unchanged text stays untouched, so a screen reader does not repeat it.
  if ($(id).textContent !== text) $(id).textContent = text;
}

function renderUpdate() {
  const view = describeUpdate(state.update);
  setText("update-status", view.text);
  const button = $("update-action");
  setText("update-action", view.label);
  button.disabled = Boolean(view.disabled);
  button.classList.toggle("primary", Boolean(view.primary));
  button.dataset.command = view.command;
  $("update-progress").hidden = view.percent === undefined;
  $("update-progress").value = view.percent ?? 0;
  $("update-reason").hidden = !view.reason;
  setText("update-reason", view.reason ? `오류 내용: ${view.reason}` : "");
  $("update-manual").hidden = !view.manual;
  clearTimeout(recheck);
  if (view.wait > 0) recheck = setTimeout(renderUpdate, Math.min(view.wait + 200, 60000));
}

function renderGrace() {
  const select = $("grace_secs");
  const choices = [...new Set([...GRACE_CHOICES, state.grace_secs])].sort((a, b) => a - b);
  const key = choices.join();
  if (select.dataset.choices !== key) {
    select.replaceChildren(...choices.map((secs) => new Option(`${duration(secs)} 뒤`, secs)));
    select.dataset.choices = key;
  }
  select.value = state.grace_secs;
}

function renderNotifications() {
  const on = state.notifications;
  $("notifications").checked = on;
  $("notification_preview").value = state.notification_preview;
  $("notification_preview").disabled = !on;
  $("test-notification").disabled = !on;
  let text = "가짜 메일로 만든 알림을 한 번 띄웁니다.";
  if (!on) text = "알림을 켜면 시험할 수 있습니다.";
  else if (testResult === true) text = "알림을 보냈습니다. 보이지 않으면 컴퓨터의 알림 설정을 확인하세요.";
  else if (testResult === false) text = "알림을 띄우지 못했습니다. 컴퓨터의 알림 설정을 확인하세요.";
  setText("test-status", text);
}

const AUTOSTART_HELP = {
  on: "컴퓨터에 로그인하면 창 없이 트레이에서 시작합니다.",
  off: "컴퓨터에 로그인하면 창 없이 트레이에서 시작합니다.",
  other_path: "다른 폴더의 Hushbox가 시작하도록 등록되어 있습니다. 켜면 지금 실행 중인 Hushbox로 바꿉니다.",
};

const MUTE_HELP = "받은편지함에서 메일을 오른쪽 클릭하면 그 발신자의 알림을 끌 수 있습니다. 끈 주소는 설정 파일에 그대로(평문) 저장합니다.";

// One row for each muted address or domain. The entries are text from the
// config file and only ever set as text.
function renderMuted() {
  const list = $("mute-list");
  const key = JSON.stringify(state.mute);
  setText("mute-help", state.mute.length ? MUTE_HELP : `알림을 끈 발신자가 없습니다. ${MUTE_HELP}`);
  if (list.dataset.entries === key) return;
  list.dataset.entries = key;
  const focused = [...list.querySelectorAll("button")].indexOf(document.activeElement);
  list.replaceChildren(...state.mute.map((entry) => {
    const name = document.createElement("span");
    name.textContent = entry.startsWith("@") ? `${entry} (도메인 전체)` : entry;
    const button = document.createElement("button");
    button.type = "button";
    button.textContent = "삭제";
    button.setAttribute("aria-label", `${entry} 알림 다시 켜기`);
    button.addEventListener("click", () => change("unmute", entry));
    const row = document.createElement("li");
    row.className = "row";
    row.append(name, button);
    return row;
  }));
  // The removed button had the keyboard: the next one gets it.
  if (focused >= 0) {
    const buttons = list.querySelectorAll("button");
    (buttons[Math.min(focused, buttons.length - 1)] ?? $("muted")).focus();
  }
}

function render() {
  setText("version", state.version);
  $("update_check").checked = state.update_check;
  renderNotifications();
  $("autostart").checked = state.autostart === "on";
  $("autostart-row").hidden = state.autostart === "unsupported";
  setText("autostart-help", AUTOSTART_HELP[state.autostart] ?? "");
  renderGrace();
  renderMuted();
  renderUpdate();
  $("settings").inert = false;
}

// Whether the daemon reports what was asked for.
function applied({ key, value }) {
  if (key === "unmute") return !state.mute.includes(value);
  return (key === "autostart" ? state.autostart === "on" : state[key]) === value;
}

function showError(message) {
  $("saved").hidden = Boolean(message);
  $("error").hidden = !message;
  setText("error", message ?? "");
}

async function refresh() {
  const latest = await invoke("settings_state");
  if (!latest) return;
  state = latest;
  if (testing && state.test_sent !== null) {
    testing = false;
    testResult = state.test_sent;
  }
  render();
  if (state.error) {
    showError(`저장하지 못했습니다. (${state.error})`);
    pending = null;
  } else if (pending && applied(pending)) {
    showError(null);
    setText("saved", "저장했습니다. 바로 적용됩니다.");
    pending = null;
  }
}

function send(command, args) {
  invoke(command, args).catch((e) => showError(`Hushbox에 요청하지 못했습니다. (${e})`));
}

function change(key, value) {
  pending = { key, value };
  testResult = null;
  setText("saved", "저장하는 중입니다.");
  showError(null);
  send("settings_change", { change: { key, value } });
}

for (const key of ["update_check", "notifications", "autostart"]) {
  $(key).addEventListener("change", (e) => change(key, e.target.checked));
}
$("grace_secs").addEventListener("change", (e) => change("grace_secs", Number(e.target.value)));
$("notification_preview").addEventListener("change", (e) => change("notification_preview", e.target.value));
$("test-notification").addEventListener("click", () => {
  testing = true;
  send("settings_test_notification");
});
$("update-action").addEventListener("click", (e) => send(e.target.dataset.command));

$("update-page").addEventListener("click", () => send("settings_open_release_page"));

window.addEventListener("hushbox-state", () => refresh().catch((e) => showError(String(e))));
// Start at login can also be changed in Task Manager: read it again when the
// user comes back, unless a change is still on its way.
window.addEventListener("focus", () => { if (!pending) send("settings_load"); });
send("settings_load");
