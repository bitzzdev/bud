const el = (id) => document.getElementById(id);
const terminal = new Set(["completed", "cancelled", "failed", "interrupted"]);
let setup;
let review;
let catalog = [];
let active = null;
let stream;
let shownStatus;
let shownRun;
let editedRun;
let usesAgentRuntime = false;
let activeProject = "";
let listingSequence = 0;
let latestWork = "";
let selection = 0;
let draftTeam = [];
let providerOptions = [];
let interactive = false;
let sending = false;
const workStages = {
  queued: "Waiting for the VPS worker…", planning: "Planning the run…",
  working: "BUD is working…", delegated: "Waiting for BUD to start…",
  interrupting: "Follow-up received. Switching at the next safe step…"
};

async function api(path, data, method = data === undefined ? "GET" : "POST") {
  const options = {method};
  if (data !== undefined) {
    options.headers = {"Content-Type": "application/json"};
    options.body = JSON.stringify(data);
  }
  const response = await fetch("/api/" + path, options);
  const body = await response.json().catch(() => ({}));
  if (!response.ok) {
    if (response.status === 401 && path !== "login") signedOut();
    throw new Error(body.error || "Request failed.");
  }
  return body;
}

function signedOut() {
  document.dispatchEvent(new Event("bud-signed-out"));
  stream?.close();
  stream = undefined;
  active = null;
  selection++;
  el("thread").replaceChildren();
  el("runs").replaceChildren();
  el("prompt").value = "";
  el("password").value = "";
  el("desk").hidden = true;
  el("login-view").hidden = false;
}

async function signedIn() {
  setup = await api("setup");
  const settings = await api("settings");
  if (setup.native) await loadReview();
  el("review-banner").hidden = !setup.native;
  el("login-view").hidden = true;
  el("desk").hidden = false;
  setProviders(settings);
  setAgents(settings);
  el("agent-field").hidden = !settings.agents?.length;
  el("project-field").hidden = !settings.projects;
  el("runtime-skill-picker").hidden = !setup.agent_runtime;
  el("runtime-config").hidden = !setup.agent_runtime;
  el("browse-workspace").hidden = !settings.projects;
  el("recent-workspace-field").hidden = !settings.projects;
  if (settings.projects) loadRecentWorkspaces().catch(() => {});
  el("free").checked = el("provider").value === "kilo" && !settings.model;
  newRun(false);
  const id = new URL(location.href).searchParams.get("run");
  loadModels(settings.model);
  if (id) await viewRun(id);
  else await listRuns();
}

async function loadReview() {
  renderReview(await api("command-review"));
}

function renderReview(status) {
  review = status;
  el("review-status").textContent = `Background reviewer ${status.enabled ? "on" : "off"} · ${status.rules} rules · ${status.saved} saved blocks`;
  el("review-toggle").textContent = status.enabled ? "Disable background reviewer" : "Enable background reviewer";
}

el("review-toggle").addEventListener("click", async () => {
  if (!review) return;
  const button = el("review-toggle");
  button.disabled = true;
  try {
    renderReview(await api("command-review", {enabled: !review.enabled}));
  } catch (error) {
    notice(error.message);
  } finally {
    button.disabled = false;
  }
});

el("login").addEventListener("submit", async (event) => {
  event.preventDefault();
  const button = event.submitter;
  button.disabled = true;
  el("login-status").textContent = "Signing in…";
  try {
    await api("login", {email: el("email").value, password: el("password").value});
    el("password").value = "";
    el("login-status").textContent = "";
    await signedIn();
  } catch (error) {
    el("login-status").textContent = error.message;
  } finally {
    button.disabled = false;
  }
});
el("logout").addEventListener("click", async () => {
  try {
    await api("logout", {});
    signedOut();
  } catch (error) {
    notice(error.message);
  }
});
function notice(message) { el("status").textContent = message; }

async function loadModels(preferred) {
  const id = el("provider").value;
  const priorModel = typeof preferred === "string" ? preferred : el("model").value;
  el("fetch").disabled = true;
  el("provider").disabled = true;
  catalog = [];
  renderModels(priorModel);
  el("catalog").textContent = "Fetching models…";
  try {
    catalog = (await api("models/" + encodeURIComponent(id))).models;
    renderModels(priorModel);
  } catch (error) {
    el("catalog").textContent = error.message;
  } finally {
    el("fetch").disabled = false;
    el("provider").disabled = false;
  }
}

function renderModels(previous = el("model").value) {
  const search = el("search").value.trim().toLowerCase();
  const matches = catalog.filter((m) => (!el("free").checked || m.free) &&
    (!el("tools").checked || m.tools === true) && (m.id + " " + m.name).toLowerCase().includes(search));
  el("model").replaceChildren(new Option(matches.length ? "Select a model" : "No matching models", ""));
  for (const m of matches) {
    const label = [m.id, m.free ? "Free" : "", m.tools ? "Tools" : ""].filter(Boolean).join(" · ");
    el("model").add(new Option(label, m.id));
  }
  if (previous && !matches.some(m => m.id === previous)) {
    el("model").add(new Option(previous + " (selected)", previous));
  }
  if (previous) el("model").value = previous;
  el("catalog").textContent = matches.length + " of " + catalog.length + " models";
  updateComposer();
}

el("provider").addEventListener("change", () => {
  renderEffort();
  el("free").checked = el("provider").value === "kilo";
  loadModels("");
});
el("fetch").addEventListener("click", loadModels);
el("model").addEventListener("change", () => {
  updateComposer();
  if (el("model").value) el("model-settings").close();
});
for (const button of el("starters").querySelectorAll("button")) {
  button.addEventListener("click", () => {
    el("prompt").value = button.dataset.prompt;
    el("prompt").focus();
  });
}
for (const control of ["search", "free", "tools"]) {
  el(control).addEventListener("input", () => renderModels());
}

function entry(label, content, style = "") {
  const article = document.createElement("article");
  article.className = "entry " + style;
  const heading = document.createElement("h3");
  heading.textContent = label;
  const body = document.createElement("pre");
  body.textContent = content;
  article.append(heading, body);
  el("thread").append(article);
  el("thread").scrollTop = el("thread").scrollHeight;
  return article;
}

async function listRuns() {
  const generation = ++listingSequence;
  const {runs, max_main_agents:capacity} = await api("runs");
  if (generation !== listingSequence || el("desk").hidden) return;
  const jobs = runs.filter(run => ["working","planning","interrupting"].includes(run.status)).length;
  el("run-capacity").textContent = capacity ? `${jobs} / ${capacity} running` : "";
  const buttons = runs.map((run) => {
    const button = document.createElement("button");
    button.className = "secondary run-item";
    const title = document.createElement("span");
    const label = run.name || run.prompt;
    title.textContent = label;
    const labels = document.createElement("div");
    labels.className = "run-labels";
    labels.append(title);
    if (run.project) {
      const project = document.createElement("span");
      project.className = "run-project";
      project.textContent = run.project;
      labels.append(project);
    }
    button.append(labels);
    button.title = [label, run.project].filter(Boolean).join("\n");
    button.setAttribute("aria-current", String(run.id === active));
    const status = document.createElement("small");
    status.textContent = run.status.replaceAll("_", " ");
    button.append(status);
    button.addEventListener("click", () => viewRun(run.id).catch(error => notice(error.message)));
    const menu = document.createElement("button");
    menu.type = "button";
    menu.className = "secondary icon-button session-menu";
    menu.textContent = "⋯";
    menu.title = "Session actions";
    menu.setAttribute("aria-label", "Session actions for " + label);
    menu.addEventListener("click", () => editSession(run));
    const row = document.createElement("div");
    row.className = "session-row";
    row.append(button, menu);
    return row;
  });
  el("runs").replaceChildren(...buttons);
}

function sidebar(open) {
  el("desk").classList.toggle("sidebar-open", open);
  el("sidebar-toggle").setAttribute("aria-expanded", String(open));
}
el("sidebar-toggle").addEventListener("click", () => sidebar(!el("desk").classList.contains("sidebar-open")));
el("pick-model").addEventListener("click", () => {
  el("model-settings").showModal();
  el("model").focus();
});

function updateComposer() {
  const interrupt = active && ["planning", "working", "interrupting"].includes(shownStatus);
  el("send").disabled = sending || (active ? !interactive : !el("model").value);

  el("send").setAttribute("aria-label", interrupt ? "Interrupt and send follow-up" : "Send message");
  el("send").title = interrupt ? "Interrupt and send follow-up" : "Send message";
  el("launch-collaborator").disabled = Boolean(active && (!interactive || terminal.has(shownStatus) || shownStatus === "paused"));
  el("prompt").placeholder = interrupt ? "Send BUD a suggestion or follow-up…" : active ? "Follow up with BUD…" : "Message BUD…";
  el("pick-model").textContent = el("model").value || "Select model";
}

function setStatus(run) {
  shownRun = run;
  el("title").textContent = run.name || "Run activity";
  el("session-actions").hidden = false;
  activeProject = run.project || "";
  shownStatus = run.status;
  usesAgentRuntime = Boolean(run.agent_runtime);
  refreshPermissions();
  interactive = run.interactive;
  el("run-working").hidden = !workStages[run.status];
  el("work-label").textContent = (run.status === "working" && latestWork) || workStages[run.status] || "";
  el("composer").hidden = !interactive;
  (interactive ? document.querySelector(".composer-controls") : document.querySelector(".run-actions")).append(el("cancel"));
  if (interactive) document.querySelector(".composer-controls").append(el("send"));
  updateComposer();
  el("context").textContent = [run.name, run.agent, run.model, run.room, run.project, run.status.replaceAll("_", " ")].filter(Boolean).join(" · ");
  const pending = run.status === "waiting_approval" && ["codex", "bud", "agent_runtime", "codex_cli", "codex_app_server", "open_code_server"].includes(run.approval?.worker);
  el("approval").hidden = !pending;
  const agentWorker = run.approval?.worker;
  const isNative = ["bud", "agent_runtime"].includes(agentWorker);
  const agentLabel = run.agent === "open_code_server" ? "OpenCode server"
    : run.agent === "codex_app_server" ? "Codex App Server"
    : run.agent === "codex_cli" ? "Codex CLI"
    : isNative ? "BUD" : "the selected agent";
  el("approval-question").textContent = isNative
    ? run.project ? "Allow BUD to edit this project and run development checks?"
      : "Allow BUD to work in a fresh workspace and run development checks?"
    : "Allow " + agentLabel + " to work on this task after approval.";
  el("approval-task").textContent = pending ? [
    run.approval.instruction,
    run.project ? (isNative || agentWorker === "codex_cli" ? "Writable project: " : "VPS project: ") + run.project : "",
    run.artifact ? "Artifact: " + run.artifact.url + "\nSHA-256: " + run.artifact.sha256 : ""
  ].filter(Boolean).join("\n\n") : "";
  el("resume").hidden = run.status !== "paused";
  el("resume-note").hidden = run.status !== "paused";
  el("cancel").hidden = terminal.has(run.status) || run.status === "waiting_approval";

}
async function refreshState(id, generation) {
  const run = await api("runs/" + id);
  if (generation !== selection) return;
  const changed = shownStatus !== run.status;
  setStatus(run);
  if (changed) await listRuns();
}

async function viewRun(id) {
  const generation = ++selection;
  stream?.close();
  hidePromptTags();
  const run = await api("runs/" + id);
  if (generation !== selection) return;
  if (active !== id) el("prompt").value = "";
  active = id;
  const url = new URL(location.href);
  url.searchParams.set("run", id);
  history.replaceState(null, "", url);
  el("title").textContent = "Run activity";
  shownStatus = null;
  latestWork = "";
  el("desk").classList.remove("new-chat");
  sidebar(false);
  el("welcome").hidden = true;
  el("starters").hidden = true;
  el("run-options").hidden = true;
  el("recent-workspace-field").hidden = true;
  for (const field of el("run-options").querySelectorAll("input")) field.disabled = true;
  el("pick-model").hidden = true;
  el("thread").hidden = false;
  el("thread").replaceChildren();
  entry("Your prompt", run.prompt, "user");
  setStatus(run);
  notice("");
  const events = new EventSource("/api/runs/" + id + "/events");
  stream = events;
  const stateEvents = new Set(["queued", "planning", "working", "delegation", "approved", "paused", "resumed", "delegated", "answer", "completed", "failed", "interrupted", "cancelled", "owner"]);
  let draft;
  events.onmessage = (message) => {
    if (generation !== selection) return;
    const event = JSON.parse(message.data);
    if (event.kind === "response_delta") {
      draft ??= entry("BUD", "", "answer streaming");
      draft.querySelector("pre").append(event.body);
      el("thread").scrollTop = el("thread").scrollHeight;
      return;
    }
    if (["response_start", "progress", "answer", "phase", "owner", "cancelled", "paused", "failed", "interrupted"].includes(event.kind)) {
      draft?.remove();
      draft = undefined;
    }
    if (event.kind === "response_start") return;
    if (event.kind === "working") latestWork = "";
    if (["phase", "tool"].includes(event.kind)) latestWork = event.body;
    if (shownStatus === "working") el("work-label").textContent = latestWork || workStages.working;
    if (event.kind !== "phase") {
      const label = {commander:"BUD · Plan", supervisor:"Supervisor", progress:"BUD · Progress", blocked:"Action blocked", answer:"BUD · Result", delegation:"Approval requested", owner:"Your follow-up", collaborator:"Sub-agent", tool:"Tool call"}[event.kind];
      entry(label || event.kind.replaceAll("_", " "), event.body, event.kind === "owner" ? "user" : event.kind);
    }
    if (event.kind === "blocked" && setup.native) loadReview().catch(() => {});
    if (stateEvents.has(event.kind)) {
      refreshState(id, generation).catch(error => notice(error.message));
    }
  };
  events.onopen = () => { if (generation === selection) notice(""); };
  events.onerror = () => {
    if (generation === selection) notice("Reconnecting to run activity…");
    refreshState(id, generation).catch(error => notice(error.message));
  };
  await listRuns();
}

function newRun(clearUrl = true) {
  shownRun = undefined;
  el("session-actions").hidden = true;
  hidePromptTags();
  activeProject = "";
  if (setup?.native) api("skills").then(data => { skillData = data; displayRooms(); }).catch(() => {});
  selection++;
  active = null;
  draftTeam = [];
  clearRuntimeSkills();
  renderDraftTeam();
  stream?.close();
  if (clearUrl) {
    const url = new URL(location.href);
    url.searchParams.delete("run");
    history.replaceState(null, "", url);
  }
  shownStatus = null;
  usesAgentRuntime = false;
  refreshPermissions();
  latestWork = "";
  el("prompt").value = "";
  el("desk").classList.add("new-chat");
  sidebar(false);
  el("title").textContent = "New chat";
  el("context").textContent = "";
  el("welcome").hidden = false;
  el("starters").hidden = false;
  el("pick-model").hidden = false;
  el("run-options").hidden = false;
  el("run-options").open = false;
  el("recent-workspace-field").hidden = el("project-field").hidden;
  if (!el("project-field").hidden) loadRecentWorkspaces().catch(() => {});
  for (const field of el("run-options").querySelectorAll("input")) field.disabled = false;
  el("run-working").hidden = true;
  el("approval").hidden = true;
  el("resume").hidden = true;
  el("resume-note").hidden = true;
  el("resume-note").value = "";
  el("cancel").hidden = true;
  document.querySelector(".composer-controls").insertBefore(el("cancel"), el("send"));
  el("composer").hidden = false;
  el("thread").replaceChildren();
  el("thread").hidden = true;
  updateComposer();
  notice("");
}

el("new").addEventListener("click", () => {
  newRun();
  listRuns().catch(error => notice(error.message));
});
el("refresh").addEventListener("click", () => listRuns().catch(error => notice(error.message)));
el("composer").addEventListener("submit", async (event) => {
  event.preventDefault();
  hidePromptTags();
  const prompt = el("prompt").value.trim();
  if (!prompt) return;
  const idBeforeSend = active;
  const generation = selection;
  sending = true;
  updateComposer();
  try {
    if (idBeforeSend) {
      await api("runs/" + idBeforeSend + "/followup", {message: prompt});
      if (generation === selection) {
        el("prompt").value = "";
        await refreshState(idBeforeSend, generation);
      }
      return;
    }
    const {id} = await api("runs", {
      provider: el("provider").value, model: el("model").value, agent: el("run-agent").value, project: el("project").value, room: el("run-room").value, artifact: el("artifact-url").value || el("artifact-sha").value ? {url:el("artifact-url").value, sha256:el("artifact-sha").value} : null, prompt: el("prompt").value, collaborators:draftTeam, effort:el("effort").value, agent_runtime_skills:Array.from(el("runtime-skills").selectedOptions, option => option.value)
    });
    if (generation === selection) {
      el("prompt").value = "";
      await viewRun(id);
    }
  } catch (error) {
    notice(error.message);
  } finally {
    sending = false;
    updateComposer();
  }
});
for (const decision of ["approve", "decline", "cancel", "resume"]) {
  el(decision).addEventListener("click", async () => {
    if (!active) return;
    const id = active;
    const generation = selection;
    try {
      const input = {decision};
      if (decision === "resume") input.note = el("resume-note").value;
      await api("runs/" + id + "/decision", input);
      if (decision === "resume") el("resume-note").value = "";
      await refreshState(id, generation);
    } catch (error) {
      notice(error.message);
    }
  });
}

function editSession(run) {
  editedRun = run;
  el("session-name").value = run.name || run.prompt.slice(0, 80);
  el("session-editor-status").textContent = terminal.has(run.status) ? "" : "Finish or cancel the run before deleting it.";
  el("session-delete").disabled = !terminal.has(run.status);
  el("session-editor").showModal();
  el("session-name").select();
}

el("session-actions").addEventListener("click", () => { if (shownRun) editSession(shownRun); });
el("session-editor-close").addEventListener("click", () => el("session-editor").close());
el("session-form").addEventListener("submit", async (event) => {
  event.preventDefault();
  const {id} = editedRun;
  const name = el("session-name").value.trim();
  if (!name) return;
  const button = event.submitter;
  button.disabled = true;
  try {
    await api("runs/" + id + "/rename", {name}, "PATCH");
    el("session-editor").close();
    if (active === id) await refreshState(id, selection);
    await listRuns();
  } catch (error) {
    el("session-editor-status").textContent = error.message;
  } finally {
    button.disabled = false;
  }
});
el("session-delete").addEventListener("click", async (event) => {
  if (!confirm("Delete this BUD session and its activity?")) return;
  const {id} = editedRun;
  const button = event.currentTarget;
  button.disabled = true;
  try {
    await api("runs/" + id, undefined, "DELETE");
    el("session-editor").close();
    if (active === id) newRun();
    await listRuns();
  } catch (error) {
    el("session-editor-status").textContent = error.message;
  } finally {
    button.disabled = false;
  }
});

function setProviders(settings, preferred = settings.provider) {
  providerOptions = settings.providers;
  el("provider").replaceChildren(...providerOptions.map(item => new Option(item.name,item.id)));
  if (preferred && providerOptions.some(item => item.id === preferred)) el("provider").value = preferred;
  renderEffort();
}

function setAgents(settings) {
  const select = el("run-agent");
  const prior = select.value;
  select.replaceChildren(new Option("None (chat)",""));
  for (const item of settings.agents || []) {
    select.add(new Option(item.kind === "codex_cli" ? "Codex CLI" : item.kind + " · " + item.model, item.kind));
  }
  if (prior && Array.from(select.options).some(option => option.value === prior)) select.value = prior;
}

el("show-inbox").addEventListener("click", async () => {
  await loadInbox();
  el("inbox-dialog").showModal();
});

async function loadInbox() {
  const data = await api("inbox");
  const list = el("inbox-list");
  list.replaceChildren();
  const notifications = data.notifications || [];
  if (notifications.length === 0) {
    el("inbox-empty").hidden = false;
    return;
  }
  el("inbox-empty").hidden = true;
  for (const n of notifications) {
    const item = document.createElement("div");
    item.className = "run-item";
    item.style.padding = "8px 10px";
    item.style.borderBottom = "1px solid #303030";
    item.style.cursor = "pointer";
    item.onclick = () => {
      el("inbox-dialog").close();
      api("inbox/" + n.id + "/read", {}).catch(() => {});
      if (n.run_id) viewRun(n.run_id).catch(error => notice(error.message));
    };
    const unread = n.read ? "" : "  [unread]";
    item.textContent = (n.kind || "notice") + unread + ": " + (n.body || "").slice(0, 160) + "  ·  " + (n.created || "");
    list.appendChild(item);
  }
}

function renderEffort() {
  const format = providerOptions.find(item => item.id === el("provider").value)?.effort_format;
  const prior = el("effort").value;
  const options = format === "thinking" ? [new Option("Thinking on (supported models)", "on")] :
    ["Minimal","Low","Medium","High"].map(label => new Option(label,label.toLowerCase()));
  el("effort").replaceChildren(new Option("Provider default",""), ...(format ? options : []));
  el("effort-field").hidden = !format;
  if (Array.from(el("effort").options).some(option => option.value === prior)) el("effort").value = prior;
}

function renderDraftTeam() {
  el("draft-count").hidden = draftTeam.length === 0;
  el("draft-count").textContent = draftTeam.length;
  el("draft-team").replaceChildren(...draftTeam.map((item,index) => {
    const button = document.createElement("button");
    button.type = "button";
    button.className = "secondary";
    button.textContent = "Remove " + item.name;
    button.addEventListener("click", () => { draftTeam.splice(index,1); renderDraftTeam(); });
    return button;
  }));
}
el("launch-collaborator").addEventListener("click", () => {
  el("launch-status").textContent = "";
  el("launch-submit").textContent = active ? "Launch now" : "Add to next run";
  el("draft-team").hidden = Boolean(active);
  el("launch-dialog").showModal();
});
el("launch-form").addEventListener("submit", async event => {
  event.preventDefault();
  const input = {name:el("launch-name").value.trim(), objective:el("launch-task").value.trim()};
  if (!input.name || !input.objective) return;
  event.submitter.disabled = true;
  try {
    if (active) await api("runs/" + active + "/collaborators",input);
    else { draftTeam.push(input); renderDraftTeam(); }
    event.target.reset();
    el("launch-dialog").close();
  } catch (error) {
    el("launch-status").textContent = error.message;
  } finally {
    event.submitter.disabled = false;
  }
});

let recentWorkspaces = [];
let recentWorkspaceRequest = 0;
function renderRecentWorkspaces() {
  const select = el("recent-workspaces");
  const current = el("project").value.trim();
  const paths = current && !recentWorkspaces.includes(current)
    ? [current, ...recentWorkspaces] : recentWorkspaces;
  select.replaceChildren(new Option("Workspace", ""));
  for (const path of paths) {
    const option = new Option(path, path);
    option.title = path;
    select.append(option);
  }
  select.value = current;
  select.title = current || "Recent workspaces";
}
async function loadRecentWorkspaces() {
  const generation = ++recentWorkspaceRequest;
  const result = await api("workspaces/recent");
  if (generation !== recentWorkspaceRequest) return;
  recentWorkspaces = result.workspaces;
  renderRecentWorkspaces();
}
el("recent-workspaces").addEventListener("change", () => {
  el("project").value = el("recent-workspaces").value;
  el("run-options").open = false;
  clearRuntimeSkills();
  hidePromptTags();
  renderRecentWorkspaces();
});
el("project").addEventListener("change", renderRecentWorkspaces);

let currentFolder;
let parentFolder;
let browseSequence = 0;
async function browse(path, search = "") {
  const generation = ++browseSequence;
  el("workspace-status").textContent = "Finding folders…";
  try {
    const result = await api("workspaces?" + new URLSearchParams({path, search}));
    if (generation !== browseSequence) return;
    currentFolder = result.path;
    parentFolder = result.parent;
    el("workspace-path").value = currentFolder;
    el("workspace-up").hidden = !parentFolder;
    el("select-workspace").hidden = !result.selectable;
    el("workspace-folders").replaceChildren(...result.folders.map(folder => {
      const button = document.createElement("button");
      button.type = "button";
      button.className = "secondary";
      button.textContent = folder.split("/").at(-1) + " ›";
      button.title = folder;
      button.addEventListener("click", () => {
        el("workspace-filter").value = "";
        browse(folder);
      });
      return button;
    }));
    el("workspace-status").textContent = result.folders.length ? "" : "No matching folders.";
  } catch (error) {
    if (generation === browseSequence) {
      el("workspace-status").textContent = error.message;
      el("workspace-folders").replaceChildren();
      el("select-workspace").hidden = true;
      el("workspace-up").hidden = true;
    }
  }
}
el("browse-workspace").addEventListener("click", () => {
  el("workspace-picker").showModal();
  el("workspace-path").value = el("project").value;
  el("workspace-filter").value = "";
  browse(el("project").value);
});
el("workspace-search").addEventListener("submit", event => {
  event.preventDefault();
  browse(el("workspace-path").value,el("workspace-filter").value);
});
el("workspace-up").addEventListener("click", () => {
  el("workspace-filter").value = "";
  if (parentFolder) browse(parentFolder);
});
el("select-workspace").addEventListener("click", () => {
  if (currentFolder) el("project").value = currentFolder;
  clearRuntimeSkills();
  renderRecentWorkspaces();
  el("workspace-picker").close();
});

async function refreshPermissions() {
  const panel=el("runtime-permissions");
  if (!active || !usesAgentRuntime || shownStatus !== "working") {
    panel.hidden=true;
    panel.replaceChildren();
    return;
  }
  const id=active;
  const response=await api("runs/"+id+"/permissions").catch(() => null);
  if (!response || id!==active) return;
  const requests=Array.isArray(response.data) ? response.data : [];
  panel.hidden=!requests.length;
  panel.replaceChildren(...requests.map(request => {
    const item=document.createElement("section");
    const title=document.createElement("p");
    title.textContent=[request.action,...(Array.isArray(request.resources) ? request.resources : [])].filter(Boolean).join(" · ") || "BUD Agent permission request";
    item.append(title);
    for (const [decision,label] of [["once","Allow once"],["reject","Reject"]]) {
      const button=document.createElement("button");
      button.type="button";
      button.textContent=label;
      button.addEventListener("click",async () => {
        try { await api("runs/"+id+"/permissions",{permission:request.id,decision}); await refreshPermissions(); }
        catch(error){ notice(error.message); }
      });
      item.append(button);
    }
    return item;
  }));
}
setInterval(() => {
  if (!document.hidden) refreshPermissions();
  if (!document.hidden && !el("desk").hidden) listRuns().catch(() => {});
}, 5000);

el("fetch-runtime-skills").addEventListener("click", async () => {
  const path=el("project").value;
  const status=el("runtime-skill-status");
  el("runtime-skills").replaceChildren();
  status.textContent="Loading skills…";
  try {
    const {skills}=await api("runtime/skills?"+new URLSearchParams({project:path}));
    if(path!==el("project").value)return;
    el("runtime-skills").replaceChildren(...skills.map(skill=>new Option(skill.name,skill.id)));
    status.textContent=skills.length ? "Select skills to attach to this run." : "No skills found for this project.";
  } catch(error) { status.textContent=error.message; }
});
function clearRuntimeSkills() {
  el("runtime-skills").replaceChildren();
  el("runtime-skill-status").textContent="";
}
el("project").addEventListener("input",clearRuntimeSkills);
el("select-workspace").addEventListener("click",clearRuntimeSkills);

const tagInput = el("prompt");
const tagPanel = el("prompt-tags");
let tagTimer;
let tagVersion = 0;
let tagFocus = -1;

function hidePromptTags() {
  clearTimeout(tagTimer);
  tagVersion++;
  tagFocus = -1;
  tagInput.removeAttribute("aria-activedescendant");
  tagPanel.replaceChildren();
  tagPanel.hidden = true;
}

function suggestPromptTags() {
  hidePromptTags();
  const project = active ? activeProject : el("project").value;
  if (!setup?.agent_runtime || !project || tagInput.selectionStart !== tagInput.selectionEnd) return;
  const end = tagInput.selectionEnd;
  const match = /(?:^|\s)([$@]"(?:[^"\\]|\\.)*|\$[\w.-]*|@[^\s"]*)$/u.exec(tagInput.value.slice(0, end));
  if (!match) return;
  const version = tagVersion;
  tagTimer = setTimeout(async () => {
    const token = match[1];
    const skill = token.startsWith("$");
    const quoted = token[1] === '"';
    let prefix = token.slice(1);
    try {
      if (quoted) prefix = JSON.parse(prefix + '"');
      const params = new URLSearchParams({project, prefix});
      const data = await api("runtime/" + (skill ? "skills" : "files") + "?" + params);
      if (version !== tagVersion) return;
      const query = prefix.toLowerCase();
      const options = skill
        ? data.skills
          .filter(item => [item.id, item.name].some(value => value?.toLowerCase().includes(query)))
          .slice(0, 25)
          .map(item => ({label:item.name || item.id, title:item.description, tag:"$" + (/^[\w.-]+$/.test(item.id) ? item.id : JSON.stringify(item.id)) + " "}))
        : data.files.map(item => ({
          label:item.name + (item.directory ? "/" : ""), title:item.path,
          tag:"@" + (item.directory ? JSON.stringify(item.path + "/").slice(0, -1) : JSON.stringify(item.path) + " "),
          directory:item.directory
        }));
      if (!skill && !prefix) options.unshift({label:"Browse approved root", tag:"@~/", directory:true});
      tagPanel.replaceChildren(...options.map((option, index) => {
        const button = document.createElement("button");
        button.type = "button";
        button.id = "prompt-tag-" + index;
        button.setAttribute("role", "option");
        button.setAttribute("aria-selected", "false");
        button.tabIndex = -1;
        button.textContent = option.label;
        button.title = option.title || "";
        button.addEventListener("mousedown", event => event.preventDefault());
        button.addEventListener("click", () => {
          if (version !== tagVersion) return;
          tagInput.setRangeText(option.tag, end - token.length, end, "end");
          tagInput.focus();
          if (option.directory) suggestPromptTags();
          else hidePromptTags();
        });
        return button;
      }));
      tagPanel.hidden = options.length === 0;
    } catch (error) {
      if (version !== tagVersion) return;
      tagPanel.textContent = error.message;
      tagPanel.hidden = false;
    }
  }, 160);
}

tagInput.addEventListener("focus", () => { el("run-options").open = false; });
tagInput.addEventListener("input", suggestPromptTags);
tagInput.addEventListener("click", suggestPromptTags);
tagInput.addEventListener("blur", hidePromptTags);
tagInput.addEventListener("keydown", event => {
  if (tagPanel.hidden) return;
  if (["ArrowLeft", "ArrowRight", "Home", "End", "Escape"].includes(event.key)) {
    hidePromptTags();
    if (event.key === "Escape") event.preventDefault();
    return;
  }
  const options = Array.from(tagPanel.querySelectorAll("button"));
  if (!options.length) return;
  if (event.key === "ArrowDown" || event.key === "ArrowUp") {
    event.preventDefault();
    const step = event.key === "ArrowDown" ? 1 : -1;
    tagFocus = tagFocus < 0 ? (step === 1 ? 0 : options.length - 1)
      : (tagFocus + step + options.length) % options.length;
    for (const [index, option] of options.entries()) option.setAttribute("aria-selected", String(index === tagFocus));
    tagInput.setAttribute("aria-activedescendant", options[tagFocus].id);
    options[tagFocus].scrollIntoView({block:"nearest"});
  }
  if (tagFocus >= 0 && (event.key === "Enter" || event.key === "Tab")) {
    event.preventDefault();
    options[tagFocus].click();
  }
});
el("project").addEventListener("input", hidePromptTags);
document.addEventListener("bud-signed-out", hidePromptTags);

signedIn().catch(error => {
  signedOut();
  if (error.message !== "Sign in to continue") el("login-status").textContent = error.message;
});
