// Runs inside the HTML returned by GET /supervision. Only the HTTP boundary is simulated.
(() => {
  const identities = "/v1/wattetheria/agent-identities";
  const provider = "/v1/wattetheria/provider-identity";
  const service = identities + "/service-agents";
  const runtime = identities + "/runtime";
  const dm = "/v1/client/friends/messages";
  const hive = "/v1/client/hives";
  const requests = [];
  const errors = [];
  window.addEventListener("error", event => errors.push(event.message));
  window.addEventListener("unhandledrejection", event => errors.push(String(event.reason)));
  const responses = new Map([
    [runtime, { identity: { agent_did: "did:key:runtime" } }],
    [provider, { provider_did: "did:key:provider" }],
    [service, { items: [
      { service_agent_identity_id: "free", service_did: "did:key:free", bound_agent_id: null },
      { service_agent_identity_id: "bound", service_did: "did:key:bound", bound_agent_id: "agent" },
      { service_agent_identity_id: "live", service_did: "did:key:live", agent_card_status: "published", bound_agent_id: null },
    ] }],
    [runtime + "/import/preview", { agent_did: "did:key:derived", fingerprint: "fp" }],
    [service + "/import/preview", { service_did: "did:key:derived", fingerprint: "fp" }],
    [dm, [{ message_id: "m1", thread_id: "t1", remote_node_id: "bob", content: "hello" }]],
    [hive, [{ feed_key: "private-room", scope_hint: "group:test" }]],
    [hive + "/messages", { messages: [] }],
    ["/v1/client/export", { payload: { public_topics: [{ feed_key: "public-room" }] } }],
    ["/v1/client/board", { messages: [{ source: "network", category: "trade", content: "offer" }] }],
    ["/v1/client/diagnostics", { entries: [{
      message: "diagnostic", timestamp: "2023-11-14T22:13:20.000Z",
      details: { timestamp_sent: 1700000000000, created_at: 1700000000000, count: 42 },
    }] }],
  ]);
  window.fetch = async (url, { method = "GET", headers, body }) => {
    const [path] = url.split("?");
    requests.push({ path, method, headers, body: body && JSON.parse(body) });
    const value = await responses.get(path);
    if (value instanceof Error) throw value;
    return { ok: true, text: async () => JSON.stringify(value ?? {}) };
  };

  const el = selector => document.querySelector(selector);
  const check = (condition, message) => { if (!condition) throw Error(message); };
  const tick = () => new Promise(resolve => setTimeout(resolve, 0));
  const writes = () => requests.filter(r => r.method !== "GET");
  const downloads = [];
  const revoked = [];
  const revoke = URL.revokeObjectURL;
  URL.revokeObjectURL = url => {
    revoked.push(url);
    revoke.call(URL, url);
  };
  document.addEventListener("click", event => {
    if (event.target.matches("a[download]")) {
      event.preventDefault();
      downloads.push(event.target.href);
    }
  });

  async function confirmation(selector, method, path) {
    for (const confirm of [false, true]) {
      requests.length = 0;
      downloads.length = 0;
      el(selector).click();
      const dialog = el("dialog[open]");
      check(dialog && !writes().length, "missing or late confirmation: " + selector);
      check(method === "DELETE" ? dialog.textContent.includes("Delete Service Agent DID") :
        dialog.querySelector("[data-confirm-ok]").textContent === "Export DID", "wrong confirmation title");
      check(dialog.textContent.includes(method === "DELETE" ? "This cannot be undone." : "Anyone with this file controls the DID."), "missing warning");
      dialog.querySelector(confirm ? "[data-confirm-ok]" : "[data-confirm-cancel]").click();
      await tick();
      check(!dialog.open, "dialog did not close");
      check(writes().length === Number(confirm), "wrong request count: " + selector + " confirm=" + confirm);
      check(downloads.length === Number(confirm && method === "POST"), "unexpected download: " + selector);
      if (downloads.length) {
        check(downloads[0].startsWith("blob:") && revoked.includes(downloads[0]), "export blob not revoked");
      }
      if (confirm) {
        const [request] = writes();
        check(request.path === path && request.method === method, "wrong identity operation: " + path);
        check(request.headers.authorization === "Bearer " + el("#token").value, "missing authorization");
      }
    }
  }

  async function reviewImport(button, path, field) {
    requests.length = 0;
    el(button).click();
    check(el("#runtime-identity-import-warning").hidden === (path !== runtime), "wrong import warning");
    el("#agent-identity-private-key").value = "test-input";
    const submit = el("#agent-identity-modal-submit");
    submit.click();
    await tick();
    check(writes().length === 1 && writes()[0].path === path + "/import/preview", "import before preview");
    check(!el("#agent-identity-import-preview").hidden && el("#agent-identity-preview-did").textContent === "did:key:derived", "wrong preview");
    check(el("#agent-identity-preview-fingerprint").textContent === "fp", "missing fingerprint");
    el("#agent-identity-modal-back").click();
    check(el("#agent-identity-import-preview").hidden && writes().length === 1, "back committed import");
    submit.click();
    await tick();
    el("#agent-identity-did").value = "did:key:changed";
    const before = responses.get(runtime);
    if (path === runtime) responses.set(runtime, Error("refresh unavailable"));
    submit.click();
    check(submit.disabled && el("#agent-identity-modal-cancel").disabled, "import must lock controls");
    await tick();
    if (path === runtime) {
      responses.set(runtime, before);
      check(el("#agent-identity-status").textContent.includes("Import succeeded, but the identity view could not refresh."), "refresh failure reported as failed import");
    }
    const [first, second, commit] = writes();
    check(writes().length === 3 && first.path === second.path && commit.path === path + "/import", "wrong import sequence");
    check(commit.method === "POST" && commit.body[field] === "did:key:derived" && commit.body.private_key === "test-input", "import did not use reviewed DID");
    check(el("#agent-identity-modal").hidden && !el("#agent-identity-private-key").value, "import did not clear key");
  }

  async function openIdentities() {
    el('[data-view="identity"]').click();
    await tick();
  }

  async function exports() {
    await openIdentities();
    await confirmation("#runtime-identity-export", "POST", runtime + "/export");
    el('[data-agent-identity-kind="service"]').click();
    await confirmation('[data-service-agent-export="free"]', "POST", service + "/free/export");
  }

  async function deletion() {
    await openIdentities();
    el('[data-agent-identity-kind="service"]').click();
    await confirmation('[data-service-agent-delete="free"]', "DELETE", service + "/free");
  }

  async function providerIdentity() {
    await openIdentities();
    check(requests.some(r => r.path === provider + "/credentials"), "provider credentials not loaded");
    check(el("#provider-identity-overview").textContent.includes("did:key:provider"), "provider DID missing");
    el('[data-agent-identity-kind="provider"]').click();
    check(!el("#provider-identity-view").hidden && el("#runtime-agent-identity-view").hidden, "provider identity not separate");
    await confirmation("#provider-identity-export", "POST", provider + "/export");
    el('[data-provider-identity-tab="credentials"]').click();
    el("#provider-credential-import").click();
    check(el("#agent-credential-modal-status").textContent.includes("did:key:provider"), "credential bound to wrong DID");
    el("#agent-credential-modal-cancel").click();
  }

  async function imports() {
    await openIdentities();
    el('[data-agent-identity-kind="service"]').click();
    await reviewImport("#service-agent-import", service, "service_did");
    el('[data-agent-identity-kind="runtime"]').click();
    const preview = runtime + "/import/preview";
    const original = responses.get(preview);
    let finish;
    responses.set(preview, new Promise(resolve => { finish = resolve; }));
    el("#runtime-identity-import").click();
    el("#agent-identity-private-key").value = "stale-input";
    el("#agent-identity-modal-submit").click();
    el("#agent-identity-modal-cancel").click();
    el("#runtime-identity-import").click();
    finish(original);
    await tick();
    check(el("#agent-identity-import-preview").hidden, "late preview overwrote a new import");
    el("#agent-identity-modal-cancel").click();
    responses.set(preview, original);
    await reviewImport("#runtime-identity-import", runtime, "agent_did");
  }

  async function published() {
    await openIdentities();
    await resetServiceNetForm({}, { agent_id: "agent", service_did: "did:key:bound" });
    const select = el("#servicenet-identity-id");
    const fixed = el("#servicenet-identity-readonly");
    check(select.disabled && el("#servicenet-identity-select-field").hidden && !el("#servicenet-identity-readonly-field").hidden, "published DID editable");
    check(fixed.readOnly && fixed.value === "did:key:bound", "wrong published DID");
    check(select.value === "bound", "editing lost the bound identity");
    await resetServiceNetForm({}, { agent_id: "unlisted", service_did: "did:key:unlisted" });
    check(fixed.value === "did:key:unlisted", "lost DID for unlisted published identity");
  }

  async function publication() {
    await openIdentities();
    const select = el("#servicenet-identity-id");
    await resetServiceNetForm({}, { agent_id: "agent", service_did: "did:key:bound" });
    await resetServiceNetForm();
    check(!select.disabled && select.value === "" && select.options.length === 2 && select.options[1].value === "free", "new publication offers unavailable DID");
    responses.set(service, { items: responses.get(service).items.filter(item => item.service_agent_identity_id !== "free") });
    await loadManagedAgentIdentities();
    await resetServiceNetForm();
    check(select.options.length === 1 && select.options[0].text === "No unpublished Service Agent DID available", "empty DID list");
  }

  function organizations() {
    renderIdentities([{ organizations: [{ name: "Local Org" }] }, { organizations: [] }]);
    const organizations = el("#identities-list").textContent;
    check(organizations.includes("Local Org") && organizations.includes("No organizations"), "organization information not rendered");
  }

  async function bootstrap() {
    check(requests.some(r => r.path === "/v1/civilization/identities"), "bootstrap did not load identities");
    el("#public-id").add(new Option("alice", "alice", true, true));
    el('[data-view="social"]').click();
    requests.length = 0;
    await refreshConsole();
    await tick();
    check(requests.filter(r => r.path === dm).length === 1, "duplicate DM request");
    check(el("#dm-list [data-dm-thread]"), "DM history not rendered: " + el("#status").textContent);
  }

  async function dmFailure() {
    await bootstrap();
    responses.set(dm, Error("DM offline"));
    await refreshConsole();
    check(el("#status").textContent.includes("DM offline") && el("#dm-list [data-dm-thread]"), "DM error cleared history");
  }

  async function hiveRecovery() {
    responses.set(hive + "/messages", Error("hive offline"));
    await bootstrap();
    check(el("#hive-messages-list").textContent.includes("hive offline"), "missing Hive error");
    responses.set(hive + "/messages", { messages: [] });
    history.replaceState(null, "", "#swarm");
    await runMessageRefresh();
    check(el("#hive-messages-list").textContent.includes("No hive messages recorded."), "empty Hive did not recover");

  }

  async function polling() {
    const delays = [];
    const schedule = window.setTimeout;
    window.setTimeout = (callback, delay, ...args) => {
      if (delay >= 10000) delays.push(delay);
      return schedule(callback, delay, ...args);
    };
    await bootstrap();
    check(delays.at(-1) === 10000, "expected a delayed first poll");
    responses.set(dm, Error("DM offline"));
    requests.length = 0;
    history.replaceState(null, "", "#overview");
    await runMessageRefresh();
    history.replaceState(null, "", "#social");
    Object.defineProperty(document, "visibilityState", { configurable: true, value: "hidden" });
    await runMessageRefresh();
    delete document.visibilityState;
    check(!requests.length, "polled hidden or inactive view");
    await runMessageRefresh();
    check(requests.length === 1 && requests[0].path === dm, "DM poll refreshed unrelated data");
    await runMessageRefresh();
    await runMessageRefresh();
    check(delays.slice(-3).join() === "20000,40000,60000", "DM retry backoff");
    window.setTimeout = schedule;
    let finish;
    responses.set(dm, new Promise(resolve => { finish = resolve; }));
    const pending = runMessageRefresh();
    responses.set(dm, [{ message_id: "new", thread_id: "new", remote_node_id: "new" }]);
    await refreshConsole();
    const thread = el("#dm-list [data-dm-thread]");
    check(thread, "new conversation missing");
    finish([]);
    await pending;
    check(thread.isConnected, "late refresh cleared the new conversation");
  }

  async function surface() {
    await bootstrap();
    check(requests.some(r => r.path === hive), "private Hive endpoint not requested");
    check(el("#hives-list").textContent.includes("private-room") && !el("#hives-list").textContent.includes("public-room"), "wrong Hive list");
    history.replaceState(null, "", "#board");
    await runMessageRefresh();
    check(el(".board-message-category")?.textContent === "[Trade]", "missing board category");
    el('[data-board-network-tab="trade"]').click();
    await tick();
    check(!el(".board-message-category") && el("#board-messages").textContent.includes("offer"), "category-specific board");
    const details = el("details[data-diagnostic-json-key]");
    check(details?.textContent.includes("Open to render formatted JSON."), "diagnostic rendered before expansion");
    // Virtual time in headless Chrome does not guarantee a compositor frame.
    window.requestAnimationFrame = callback => setTimeout(callback, 0);
    details.open = true;
    details.dispatchEvent(new Event("toggle"));
    await tick();
    const row = JSON.parse(details.querySelector("pre").textContent);
    check(typeof row.timestamp_sort === "string" && row.details.timestamp_sent === row.timestamp_sort && row.details.created_at === row.timestamp_sort && row.details.count === 42, "diagnostic timestamps");
  }

  window.addEventListener("load", async () => {
    try {
      const cases = {
        exports, deletion, providerIdentity, imports, publication, published, organizations,
        bootstrap, dmFailure, hiveRecovery, polling, surface,
      };
      await cases[new URLSearchParams(location.search).get("case")]();
      await tick();
      check(!errors.length, errors.join("; "));
      document.body.textContent = "console checks passed";
    } catch (error) {
      document.body.textContent = error.stack;
    }
  });
})();
