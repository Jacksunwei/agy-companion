import assert from "node:assert/strict";
import { afterEach, beforeEach, describe, it } from "node:test";
import { CURATED_MODEL_CATALOG } from "../src/catalogs.ts";
import { formatCodexStatusBadge } from "../src/codex_settings.ts";
import type { SettingsSnapshot } from "../src/types.ts";
import { createSettingsHarness, loadActiveSnapshot, loadOfflineSnapshot, makeState } from "./helpers/fixtures.ts";
import { FakeEvent, installFakeDom, type FakeDomEnv } from "./fake_dom.ts";

let env: FakeDomEnv;

beforeEach(() => {
  env = installFakeDom();
});

afterEach(() => {
  env.teardown();
});

describe("createSettingsView API key lifecycle, enabled_models, Advanced plan & Unix/Windows proxy", () => {
  const makeHarness = () => createSettingsHarness(env);

  it("drives symmetric compact Google AI Studio lifecycle: unconfigured key-row, configured header Test/Replace/Clear, Escape cancel, focus guard, and 2-click Clear", () => {
    const { view, root, calls, tooltip } = makeHarness();
    const offline = loadOfflineSnapshot();

    // Unconfigured: "Not set", Get API key visible, Test/Replace/Clear hidden, inline key-row open, Enabled models hidden
    view.update(makeState({ snapshot: offline }));
    assert.equal(root.querySelector("h2.sec-kicker")?.textContent, "Antigravity");
    root.querySelector('[data-settings-row="gemini"]')!.click();
    const geminiCard = root.querySelector('[data-provider="gemini"]')!;
    assert.equal(geminiCard.getAttribute("aria-label"), null);
    assert.equal(geminiCard.querySelector("h3.prov-title")?.textContent, "Google AI Studio");
    assert.equal(geminiCard.querySelector("h4.sec-t")?.textContent, "Enabled models");
    const keyRow = geminiCard.querySelector(".key-row")!;
    const keyLabel = keyRow.querySelector('label.visually-hidden[for="gemini-api-key"]');
    assert.ok(keyLabel, "Expected programmatic visually-hidden <label for=gemini-api-key>");
    assert.equal(keyLabel.textContent, "Google AI Studio API key");
    const keyInput = geminiCard.querySelector("#gemini-api-key")!;
    assert.equal(keyInput.getAttribute("aria-label"), null);
    const headerBtns = geminiCard.querySelectorAll(".prov-actions button");
    const getKeyBtn = headerBtns.find((b) => b.textContent === "Get API key \u2197")!;
    const testBtn = headerBtns.find((b) => b.textContent === "Test")!;
    const replaceBtn = headerBtns.find((b) => b.textContent === "Replace")!;
    const clearBtn = headerBtns.find((b) => b.textContent === "Clear")!;
    const keyBtns = keyRow.querySelectorAll("button");
    const saveBtn = keyBtns.find((b) => b.textContent === "Save")!;
    const cancelEditBtn = keyBtns.find((b) => b.textContent === "Cancel")!;
    const modSec = geminiCard.querySelector(".divider")!;

    assert.ok(geminiCard.textContent.includes("Not set"));
    assert.equal(getKeyBtn.hidden, false);
    assert.equal(testBtn.hidden, true);
    assert.equal(replaceBtn.hidden, true);
    assert.equal(clearBtn.hidden, true);
    assert.equal(keyRow.hidden, false);
    assert.equal(saveBtn.disabled, true);
    assert.equal(cancelEditBtn.hidden, true);
    assert.equal(modSec.hidden, true);

    // Get API key external link
    getKeyBtn.click();
    assert.equal(calls.at(-1), "open:https://aistudio.google.com/api-keys");

    // Draft typing fires onDraftChange, enables Save, Enter fires onSaveKey
    keyInput.focus();
    keyInput.value = "synthetic-draft-key";
    keyInput.dispatchEvent(new FakeEvent("input", { bubbles: true }));
    assert.equal(calls.at(-1), "draft:synthetic-draft-key");

    view.update(makeState({ snapshot: offline, apiKeyDraft: "synthetic-draft-key" }));
    assert.equal(saveBtn.disabled, false);
    // IME composition Enter must NOT submit
    const callsBeforeIme = calls.length;
    keyInput.dispatchEvent(new FakeEvent("keydown", { bubbles: true, key: "Enter", isComposing: true }));
    keyInput.dispatchEvent(new FakeEvent("keydown", { bubbles: true, key: "Enter", keyCode: 229 }));
    assert.equal(calls.length, callsBeforeIme);

    keyInput.dispatchEvent(new FakeEvent("keydown", { bubbles: true, key: "Enter" }));
    assert.equal(calls.at(-1), "saveKey");

    // While focused, background update must not clobber active typing
    view.update(makeState({ snapshot: loadActiveSnapshot(), apiKeyDraft: "" }));
    assert.equal(keyInput.value, "synthetic-draft-key");

    // Explicit clearKeyInputDom() clears value
    view.clearKeyInputDom();
    assert.equal(keyInput.value, "");

    // Configured steady state: masked hint shown, key-row collapsed, header shows Test/Replace/Clear, Enabled models visible
    view.update(makeState({ snapshot: loadActiveSnapshot(), apiKeyDraft: "" }));
    assert.ok(geminiCard.textContent.includes("AIza...1234"));
    assert.equal(keyRow.hidden, true);
    assert.equal(getKeyBtn.hidden, true);
    assert.equal(testBtn.hidden, false);
    assert.equal(testBtn.disabled, false);
    assert.equal(replaceBtn.hidden, false);
    assert.equal(clearBtn.hidden, false);
    assert.equal(modSec.hidden, false);

    testBtn.click();
    assert.equal(calls.at(-1), "testConn");

    // Non-error keyFeedback ("Connected · Google AI Studio", "Testing connection…") renders inline
    // inside .prov-id right next to the API key tag, keeping the below-row .status-line hidden.
    const geminiProvId = geminiCard.querySelector(".prov-id")!;
    const geminiInlineStatus = geminiProvId.querySelector(".prov-inline-status")!;
    const geminiStatusLine = geminiCard.querySelector(".status-line")!;
    assert.ok(geminiInlineStatus, "expected .prov-inline-status inside .prov-id");
    assert.equal(geminiInlineStatus.hidden, true);

    view.update(
      makeState({
        snapshot: loadActiveSnapshot(),
        keyFeedback: { tone: "ok", text: "Connected \u00b7 Google AI Studio" },
      }),
    );
    assert.equal(geminiInlineStatus.hidden, false);
    assert.equal(geminiInlineStatus.className, "prov-inline-status ok");
    assert.equal(geminiInlineStatus.textContent, "Connected \u00b7 Google AI Studio");
    assert.equal(geminiStatusLine.hidden, true);

    // Hovering a Gemini chip shows tooltip without .tip-sub
    const geminiChips = geminiCard.querySelectorAll(".m-chip");
    assert.equal(geminiChips.length, CURATED_MODEL_CATALOG.length);
    geminiChips[0].dispatchEvent(new FakeEvent("mouseenter"));
    const geminiTip = env.document.getElementById("model-tooltip")!;
    assert.equal(geminiTip.classList.contains("visible"), true);
    assert.equal(geminiTip.querySelector(".tip-sub"), null);
    geminiChips[0].dispatchEvent(new FakeEvent("mouseleave"));
    env.flushTimers();

    // Error keyFeedback renders on the full-width .status-line below instead of the header inline slot
    view.update(
      makeState({
        snapshot: loadActiveSnapshot(),
        keyFeedback: { tone: "err", text: "Invalid API key (400)" },
      }),
    );
    assert.equal(geminiInlineStatus.hidden, true);
    assert.equal(geminiStatusLine.hidden, false);
    assert.equal(geminiStatusLine.className, "status-line err");
    assert.equal(geminiStatusLine.textContent, "Invalid API key (400)");

    // Clearing keyFeedback (e.g. after auto-dismiss) hides both
    view.update(makeState({ snapshot: loadActiveSnapshot(), keyFeedback: null }));
    assert.equal(geminiInlineStatus.hidden, true);
    assert.equal(geminiStatusLine.hidden, true);

    // Replace opens inline key-row with Cancel + swaps header to Get API key; Escape or Cancel closes
    replaceBtn.click();
    assert.equal(calls.at(-1), "openGeminiKeyEdit");
    view.update(
      makeState({ snapshot: loadActiveSnapshot(), geminiKeyEditOpen: true, apiKeyDraft: "" }),
    );
    assert.equal(keyRow.hidden, false);
    assert.equal(getKeyBtn.hidden, false);
    assert.equal(testBtn.hidden, true);
    assert.equal(replaceBtn.hidden, true);
    assert.equal(clearBtn.hidden, true);
    assert.equal(cancelEditBtn.hidden, false);
    keyInput.dispatchEvent(new FakeEvent("keydown", { bubbles: true, key: "Escape" }));
    assert.equal(calls.at(-1), "cancelGeminiKeyEdit");
    cancelEditBtn.click();
    assert.equal(calls.at(-1), "cancelGeminiKeyEdit");

    // 2-click Clear confirm
    view.update(makeState({ snapshot: loadActiveSnapshot(), geminiKeyEditOpen: false }));
    clearBtn.click();
    assert.equal(calls.at(-1), "toggleClear");
    view.update(makeState({ snapshot: loadActiveSnapshot(), clearConfirmOpen: true }));
    const clearRow = geminiCard.querySelector(".confirm-row")!;
    assert.equal(clearRow.hidden, false);
    const [confirmClearBtn, cancelClearBtn] = clearRow.querySelectorAll("button");
    confirmClearBtn.click();
    cancelClearBtn.click();
    assert.deepEqual(calls.slice(-2), ["clearKey", "cancelClear"]);

    tooltip.destroy();
  });

  it("renders 6 enabled_models checkboxes, [] pause notice hiding modelFeedback, and Restore defaults", () => {
    const { view, root, calls, tooltip } = makeHarness();
    const active = loadActiveSnapshot();

    view.update(
      makeState({
        snapshot: active,
        modelFeedback: { tone: "ok", text: "Saved" },
      }),
    );
    const geminiCard = root.querySelector('[data-provider="gemini"]')!;
    const chips = geminiCard.querySelectorAll(".m-chip");
    assert.equal(chips.length, 6);
    assert.equal(chips[0].getAttribute("role"), "checkbox");
    assert.equal(chips[0].getAttribute("aria-checked"), "false");
    assert.equal(chips[0].getAttribute("aria-describedby"), null);
    assert.equal(chips[1].getAttribute("aria-checked"), "true");
    assert.equal(chips[2].getAttribute("aria-checked"), "true");
    assert.equal(chips[3].getAttribute("aria-checked"), "false");
    assert.equal(chips[4].getAttribute("aria-checked"), "false");
    assert.equal(chips[4].getAttribute("aria-describedby"), null);
    chips[4].click();
    assert.equal(calls.at(-1), "toggleModel:gemini-4-argon");

    const zeroBox = geminiCard.querySelector(".zero-models-note")!;
    assert.equal(zeroBox.hidden, true);

    // 0-models pause state
    const pausedSnap: SettingsSnapshot = {
      ...active,
      config: {
        ...active.config,
        providers: {
          ...active.config.providers,
          gemini: { ...active.config.providers.gemini, enabled_models: [] },
        },
      },
    };
    view.update(
      makeState({
        snapshot: pausedSnap,
        modelFeedback: { tone: "ok", text: "Should be hidden when 0 enabled" },
      }),
    );
    assert.ok(geminiCard.textContent.includes("0 enabled"));
    assert.equal(zeroBox.hidden, false);
    const statusLines = geminiCard.querySelectorAll(".status-line");
    assert.equal(statusLines[1].hidden, true);

    zeroBox.querySelector("button")!.click();
    assert.equal(calls.at(-1), "restoreDefaults");

    tooltip.destroy();
  });

  it("renders collapsed Advanced disclosure, Antigravity plan radio cards, Auto-check updates switch, Unix 2-click Disable/Re-enable/Re-check, and Windows hiding Local proxy", () => {
    const { view, root, calls, tooltip } = makeHarness();
    const active = loadActiveSnapshot();

    view.update(makeState({ snapshot: active }));
    root.querySelector('[data-settings-row="advanced-plan"]')!.click();
    const advDetails = root.querySelector("details.adv-details")!;
    assert.equal(advDetails.open, true);
    assert.equal(advDetails.classList.contains("is-detail-flat"), true);
    assert.equal(
      root.querySelector(".adv-hint")?.textContent,
      "Plan \u00b7 Updates \u00b7 Local proxy",
    );

    // Antigravity plan radios: native <fieldset>/<legend>, explicit id/for, zero JS .sel class
    const planFieldset = root.querySelector("fieldset.plan-fieldset")!;
    assert.ok(planFieldset);
    assert.equal(planFieldset.querySelector("legend.field-lbl")?.textContent, "Antigravity plan");
    assert.equal(planFieldset.querySelector('[role="radiogroup"]'), null);
    const planLabels = planFieldset.querySelectorAll("label.pr-row");
    assert.equal(planLabels.length, 3);
    for (const lbl of planLabels) {
      assert.equal(lbl.classList.contains("sel"), false, "Must rely on CSS :has(:checked), not .sel");
    }
    const planRadios = root.querySelectorAll('input[name="antigravity-plan"]');
    assert.equal(planRadios.length, 3);
    assert.equal(planRadios[0].id, "antigravity-plan-auto");
    assert.equal(planLabels[0].getAttribute("for"), "antigravity-plan-auto");
    assert.equal(planRadios[0].checked, true);
    const autoBadge = root.querySelector(".pr-row .tag-brand")!;
    assert.equal(autoBadge.hidden, false);
    assert.equal(autoBadge.textContent, "Organization");

    // Select Personal radio
    planRadios[1].checked = true;
    planRadios[1].dispatchEvent(new FakeEvent("change", { bubbles: true }));
    assert.equal(calls.at(-1), "plan:personal");

    // Auto-check for updates single-row toggle switch (between Antigravity plan and Local proxy)
    const updatesWrap = root.querySelector(".updates-ctrl-wrap")!;
    assert.ok(updatesWrap);
    assert.equal(updatesWrap.hidden, false);
    assert.equal(updatesWrap.querySelector("h3.sec-t")?.textContent, "Auto-check for updates");
    assert.equal(updatesWrap.querySelector(".opt-sub")?.textContent, "Checks hourly while running");
    const autoSwitch = updatesWrap.querySelector('button[role="switch"]')!;
    assert.ok(autoSwitch);
    assert.equal(autoSwitch.getAttribute("aria-label"), "Auto-check for updates");
    assert.equal(autoSwitch.getAttribute("aria-checked"), "true");
    assert.equal(autoSwitch.disabled, false);
    autoSwitch.click();
    assert.equal(calls.at(-1), "autoCheckUpdates:false");

    // User opt-out (auto_check_enabled: false, not env-disabled) flips switch off while keeping it interactive
    view.update(
      makeState({
        snapshot: {
          ...active,
          config: { ...active.config, check_for_updates: false },
          update: {
            state: "up_to_date",
            channel: "npx",
            current_version: "0.1.0",
            latest_version: "0.1.0",
            can_one_click_upgrade: true,
            fallback_command: "npx -y agy-companion@latest install",
            checked_at_ms: 1_760_000_000_000,
            error: null,
            checking: false,
            check_error: null,
            last_attempt_at_ms: 1_760_000_000_000,
            manual_cooldown_remaining_secs: null,
            auto_check_enabled: false,
            auto_check_disabled_by_env: false,
          },
        },
      }),
    );
    assert.equal(autoSwitch.getAttribute("aria-checked"), "false");
    assert.equal(autoSwitch.disabled, false);
    assert.equal(updatesWrap.querySelector(".opt-sub")?.textContent, "Checks hourly while running");
    autoSwitch.click();
    assert.equal(calls.at(-1), "autoCheckUpdates:true");

    // Env kill-switch locks switch disabled in off position with env subline
    view.update(
      makeState({
        snapshot: {
          ...active,
          update: {
            state: "disabled",
            channel: "npx",
            current_version: "0.1.0",
            latest_version: null,
            can_one_click_upgrade: true,
            fallback_command: "npx -y agy-companion@latest install",
            checked_at_ms: null,
            error: null,
            checking: false,
            check_error: null,
            last_attempt_at_ms: null,
            manual_cooldown_remaining_secs: null,
            auto_check_enabled: false,
            auto_check_disabled_by_env: true,
          },
        },
      }),
    );
    assert.equal(autoSwitch.getAttribute("aria-checked"), "false");
    assert.equal(autoSwitch.disabled, true);
    assert.equal(
      updatesWrap.querySelector(".opt-sub")?.textContent,
      "Disabled by environment variable",
    );

    // Restore active state for Local proxy checks
    view.update(makeState({ snapshot: active }));

    // Unix Local proxy: semantic <h3>, Active -> 2-click Disable proxy -> Confirm / Cancel
    const advSeps = root.querySelectorAll(".adv-sep");
    const proxyWrap = advSeps[1]!;
    assert.equal(proxyWrap.querySelector("h3.sec-t")?.textContent, "Local proxy");
    assert.equal(proxyWrap.hidden, false);
    assert.ok(proxyWrap.textContent.includes("Active"));
    const disableBtn = proxyWrap
      .querySelectorAll("button")
      .find((b) => b.textContent === "Disable proxy")!;
    assert.equal(disableBtn.hidden, false);
    disableBtn.click();
    assert.equal(calls.at(-1), "openDisableConfirm");

    view.update(makeState({ snapshot: active, advOpen: true, disableProxyConfirmOpen: true }));
    const disableConfirmRow = proxyWrap.querySelector(".confirm-row")!;
    assert.equal(disableConfirmRow.hidden, false);
    const [confirmDisableBtn, cancelDisableBtn] = disableConfirmRow.querySelectorAll("button");
    confirmDisableBtn.click();
    cancelDisableBtn.click();
    assert.deepEqual(calls.slice(-2), ["disableProxy", "cancelDisable"]);

    // Unix enabled && !hybrid_active -> "Reopen Antigravity" badge
    view.update(
      makeState({
        snapshot: {
          ...active,
          launcher_integration: active.launcher_integration
            ? { ...active.launcher_integration, state: "enabled", enabled: true, hybrid_active: false }
            : null,
        },
      }),
    );
    assert.ok(proxyWrap.textContent.includes("Reopen Antigravity"));

    // Unix Disabled (Journey 4a: hybrid_active=true) -> Disabled pill + next-launch subcopy + Re-enable proxy
    view.update(
      makeState({
        snapshot: {
          ...active,
          launcher_integration: active.launcher_integration
            ? { ...active.launcher_integration, state: "disabled", enabled: false, hybrid_active: true }
            : null,
        },
      }),
    );
    const proxyBadge = proxyWrap.querySelector(".tag")!;
    const proxySub = proxyWrap.querySelector(".opt-sub")!;
    assert.equal(proxyBadge.className, "tag tag-warn");
    assert.equal(proxyBadge.textContent, "Disabled");
    assert.equal(
      proxySub.textContent,
      "Enabled models still work in this session, but won't load after you reopen Antigravity.",
    );
    const enableBtn = proxyWrap
      .querySelectorAll("button")
      .find((b) => b.textContent === "Re-enable proxy")!;
    assert.equal(enableBtn.hidden, false);
    enableBtn.click();
    assert.equal(calls.at(-1), "enableProxy");

    // Unix Disabled (Journey 4b: hybrid_active=false) -> Disabled pill + offline-models subcopy
    view.update(
      makeState({
        snapshot: {
          ...active,
          launcher_integration: active.launcher_integration
            ? { ...active.launcher_integration, state: "disabled", enabled: false, hybrid_active: false }
            : null,
        },
      }),
    );
    assert.equal(proxyBadge.className, "tag tag-warn");
    assert.equal(proxyBadge.textContent, "Disabled");
    assert.ok(proxySub.textContent.includes("Local proxy is disabled. Re-enable it, then "));
    assert.equal(enableBtn.hidden, false);

    // Unix Manual -> Re-check
    view.update(makeState({ snapshot: loadOfflineSnapshot() }));
    const recheckBtn = proxyWrap
      .querySelectorAll("button")
      .find((b) => b.textContent === "Re-check")!;
    assert.equal(recheckBtn.hidden, false);
    recheckBtn.click();
    assert.equal(calls.at(-1), "recheck");

    // Windows hides Local proxy section, keeps Auto-check switch visible, and updates hint to "Plan · Updates"
    view.update(makeState({ snapshot: { ...active, platform: "windows" } }));
    assert.equal(updatesWrap.hidden, false);
    assert.equal(proxyWrap.hidden, true);
    assert.equal(root.querySelector(".adv-hint")?.textContent, "Plan \u00b7 Updates");

    tooltip.destroy();
  });

  it("drives OpenAI Codex card across signed-out, pending (sync open + copy + cancel + manual paste), and signed-in (Test, 2-click Sign out, 4 GPT-6.x chips, 0-models restore)", () => {
    assert.equal(formatCodexStatusBadge("pro", "j***@example.com"), "Pro \u00b7 j***@example.com");
    assert.equal(formatCodexStatusBadge("plus", null), "Plus");
    assert.equal(formatCodexStatusBadge(null, "acct...9999"), "acct...9999");
    assert.equal(formatCodexStatusBadge(null, null), "Signed in");

    const { view, root, calls, tooltip } = makeHarness();
    const base = loadActiveSnapshot();
    const codexCard = root.querySelector('[data-provider="codex"]')!;
    assert.ok(codexCard, "OpenAI Codex card must be stacked inside .provider-stack");
    assert.equal(codexCard.getAttribute("aria-label"), null);
    assert.equal(codexCard.querySelector("h3.prov-title")?.textContent, "OpenAI Codex");
    assert.equal(codexCard.querySelector("h4.sec-t")?.textContent, "Enabled models");

    // 1. Signed-out state: header has Sign in with ChatGPT button, Test & Sign out hidden
    view.update(makeState({ snapshot: base }));
    assert.ok(codexCard.textContent.includes("Not signed in"));
    const codexActions = codexCard.querySelector(".prov-actions")!;
    const pendingWrap = codexCard.querySelector(".codex-pending")!;
    const headerBtns = codexActions.querySelectorAll("button");
    const signInBtn = headerBtns.find((b) => b.textContent === "Sign in with ChatGPT \u2197")!;
    const codexTestBtn = headerBtns.find((b) => b.textContent === "Test")!;
    const codexSignOutBtn = headerBtns.find((b) => b.textContent === "Sign out")!;
    assert.equal(codexActions.hidden, false);
    assert.equal(signInBtn.hidden, false);
    assert.equal(codexTestBtn.hidden, true);
    assert.equal(codexSignOutBtn.hidden, true);
    assert.equal(pendingWrap.hidden, true);
    signInBtn.click();
    assert.equal(calls.at(-1), "codexStart");

    // 2. Pending state with authorize_url (sync Open, Copy link, Cancel, and manual fallback)
    view.update(
      makeState({
        snapshot: { ...base, codex_login_pending: true },
        codexAuthorizeUrl: "https://auth.openai.com/oauth/authorize?state=abc",
        codexManualFallbackOpen: true,
        codexManualInputDraft: "",
      }),
    );
    assert.equal(codexActions.hidden, true);
    assert.equal(pendingWrap.hidden, false);
    assert.ok(codexCard.textContent.includes("Signing in\u2026"));
    assert.ok(pendingWrap.textContent.includes("Complete sign-in in your browser\u2026"));

    const pendingBtns = pendingWrap.querySelectorAll(".act-row button");
    const openPageBtn = pendingBtns.find((b) => b.textContent === "Open sign-in page \u2197")!;
    const copyLinkBtn = pendingBtns.find((b) => b.textContent === "Copy link")!;
    const cancelLoginBtn = pendingBtns.find((b) => b.textContent === "Cancel")!;
    const completeBtn = pendingBtns.find((b) => b.textContent === "Complete sign-in")!;
    assert.equal(openPageBtn.hidden, false);
    assert.equal(copyLinkBtn.hidden, false);
    assert.equal(completeBtn.disabled, true);

    openPageBtn.click();
    copyLinkBtn.click();
    cancelLoginBtn.click();
    assert.deepEqual(calls.slice(-3), ["codexOpenPending", "codexCopyPending", "codexCancel"]);

    const manualLabel = codexCard.querySelector('label.visually-hidden[for="codex-callback-input"]');
    assert.ok(manualLabel, "Expected programmatic visually-hidden <label for=codex-callback-input>");
    const manualInput = codexCard.querySelector("#codex-callback-input")!;
    assert.equal(manualInput.getAttribute("aria-label"), null);
    manualInput.focus();
    manualInput.value = "http://localhost:1455/auth/callback?code=c1&state=s1";
    manualInput.dispatchEvent(new FakeEvent("input", { bubbles: true }));
    assert.equal(calls.at(-1), "codexDraft:http://localhost:1455/auth/callback?code=c1&state=s1");

    view.update(
      makeState({
        snapshot: { ...base, codex_login_pending: true },
        codexAuthorizeUrl: "https://auth.openai.com/oauth/authorize?state=abc",
        codexManualFallbackOpen: true,
        codexManualInputDraft: "http://localhost:1455/auth/callback?code=c1&state=s1",
      }),
    );
    assert.equal(completeBtn.disabled, false);
    // IME composition Enter must NOT complete login
    const codexCallsBeforeIme = calls.length;
    manualInput.dispatchEvent(new FakeEvent("keydown", { bubbles: true, key: "Enter", isComposing: true }));
    manualInput.dispatchEvent(new FakeEvent("keydown", { bubbles: true, key: "Enter", keyCode: 229 }));
    assert.equal(calls.length, codexCallsBeforeIme);

    manualInput.dispatchEvent(new FakeEvent("keydown", { bubbles: true, key: "Enter" }));
    assert.equal(calls.at(-1), "codexComplete");
    view.clearCodexManualInputDom();
    assert.equal(manualInput.value, "");

    // 3. Signed-in state: status badge + title tooltip, header Test + Sign out, inline 2-click Sign out, 4 GPT-6.x chips, 0-models Restore defaults
    const codexSignedInSnap: SettingsSnapshot = {
      ...base,
      codex_login_pending: false,
      config: {
        ...base.config,
        providers: {
          ...base.config.providers,
          codex: {
            ...base.config.providers.codex,
            authenticated: true,
            plan_type: "pro",
            account_hint: "j***@example.com",
            enabled_models: ["gpt-6.3-astra", "gpt-6.2-sol"],
          },
        },
      },
    };
    view.update(makeState({ snapshot: codexSignedInSnap }));
    assert.equal(codexActions.hidden, false);
    assert.equal(signInBtn.hidden, true);
    assert.equal(codexTestBtn.hidden, false);
    assert.equal(codexSignOutBtn.hidden, false);
    assert.equal(pendingWrap.hidden, true);
    assert.ok(codexCard.textContent.includes("Pro \u00b7 j***@example.com"));
    const codexTag = codexCard.querySelector(".codex-status-tag")!;
    assert.equal(codexTag.title, "Pro \u00b7 j***@example.com");

    assert.equal(codexTestBtn.disabled, false);
    codexTestBtn.click();
    assert.equal(calls.at(-1), "codexTest");

    // Codex non-error feedback when signed in renders inline next to the status tag; errors stay below
    const codexProvId = codexCard.querySelector(".prov-id")!;
    const codexInlineStatus = codexProvId.querySelector(".prov-inline-status")!;
    const codexStatusLine = codexCard.querySelector(".status-line")!;
    assert.ok(codexInlineStatus, "expected .prov-inline-status inside codex .prov-id");
    view.update(
      makeState({
        snapshot: codexSignedInSnap,
        codexFeedback: { tone: "ok", text: "Connected \u00b7 OpenAI Codex" },
      }),
    );
    assert.equal(codexInlineStatus.hidden, false);
    assert.equal(codexInlineStatus.className, "prov-inline-status ok");
    assert.equal(codexInlineStatus.textContent, "Connected \u00b7 OpenAI Codex");
    assert.equal(codexStatusLine.hidden, true);

    view.update(
      makeState({
        snapshot: codexSignedInSnap,
        codexFeedback: { tone: "err", text: "Token expired" },
      }),
    );
    assert.equal(codexInlineStatus.hidden, true);
    assert.equal(codexStatusLine.hidden, false);
    assert.equal(codexStatusLine.textContent, "Token expired");

    codexSignOutBtn.click();
    assert.equal(calls.at(-1), "codexToggleSignOut");
    view.update(makeState({ snapshot: codexSignedInSnap, codexSignOutConfirmOpen: true }));
    const signOutRow = codexCard.querySelector(".confirm-row")!;
    assert.equal(signOutRow.hidden, false);
    const [confirmSignOutBtn, cancelSignOutBtn] = signOutRow.querySelectorAll("button");
    confirmSignOutBtn.click();
    cancelSignOutBtn.click();
    assert.deepEqual(calls.slice(-2), ["codexDisconnect", "codexCancelSignOut"]);

    const codexChips = codexCard.querySelectorAll(".m-chip");
    assert.equal(codexChips.length, 4);
    assert.equal(codexChips[0].getAttribute("aria-checked"), "true");
    assert.equal(codexChips[1].getAttribute("aria-checked"), "true");
    assert.equal(codexChips[2].getAttribute("aria-checked"), "false");
    assert.equal(codexChips[3].getAttribute("aria-checked"), "false");
    codexChips[0].dispatchEvent(new FakeEvent("mouseenter"));
    const codexTip = env.document.getElementById("model-tooltip")!;
    assert.equal(codexTip.classList.contains("visible"), true);
    assert.equal(codexTip.querySelector(".tip-sub"), null);
    codexChips[0].dispatchEvent(new FakeEvent("mouseleave"));
    env.flushTimers();
    codexChips[2].click();
    assert.equal(calls.at(-1), "codexToggleModel:gpt-6.1-terra");

    // 0-models state reveals Restore defaults
    const codexPausedSnap: SettingsSnapshot = {
      ...codexSignedInSnap,
      config: {
        ...codexSignedInSnap.config,
        providers: {
          ...codexSignedInSnap.config.providers,
          codex: { ...codexSignedInSnap.config.providers.codex, enabled_models: [] },
        },
      },
    };
    view.update(makeState({ snapshot: codexPausedSnap }));
    const codexZeroBox = codexCard.querySelector(".zero-models-note")!;
    assert.equal(codexZeroBox.hidden, false);
    codexZeroBox.querySelector("button")!.click();
    assert.equal(calls.at(-1), "codexRestoreDefaults");

    tooltip.destroy();
  });


  it("drives symmetric Cloud-only Ollama card across unconfigured, configured, Replace/Cancel/Escape, 2-click Clear, 12 model chips & Usage limits", () => {
    const { view, root, calls, tooltip } = makeHarness();
    const offline = loadOfflineSnapshot();

    view.update(makeState({ snapshot: offline }));
    root.querySelector('[data-settings-row="ollama"]')!.click();
    const cards = root.querySelectorAll(".provider-stack > .prov-card");
    assert.equal(cards[cards.length - 1]?.getAttribute("data-provider"), "opencode-go");
    assert.equal(cards[cards.length - 2]?.getAttribute("data-provider"), "openrouter");
    assert.equal(cards[cards.length - 3]?.getAttribute("data-provider"), "ollama-local");
    assert.equal(cards[cards.length - 4]?.getAttribute("data-provider"), "ollama");
    const ollamaCard = root.querySelector('[data-provider="ollama"]')!;
    assert.equal(ollamaCard.querySelector("h3.prov-title")?.textContent, "Ollama Cloud");

    // Cloud-only guardrail: zero connection-mode toggles or base_url inputs
    assert.equal(ollamaCard.querySelector('[role="switch"]'), null);
    assert.equal(ollamaCard.querySelector('input[type="radio"]'), null);
    assert.equal(ollamaCard.textContent.includes("11434"), false);

    const keyRow = ollamaCard.querySelector(".key-row")!;
    const keyLabel = keyRow.querySelector('label.visually-hidden[for="ollama-api-key"]');
    assert.ok(keyLabel);
    assert.equal(keyLabel.textContent, "Ollama API key");
    const keyInput = ollamaCard.querySelector("#ollama-api-key")!;
    const headerBtns = ollamaCard.querySelectorAll(".prov-actions button");
    const getKeyBtn = headerBtns.find((b) => b.textContent === "Get API key \u2197")!;
    const testBtn = headerBtns.find((b) => b.textContent === "Test")!;
    const replaceBtn = headerBtns.find((b) => b.textContent === "Replace")!;
    const clearBtn = headerBtns.find((b) => b.textContent === "Clear")!;
    const keyBtns = keyRow.querySelectorAll("button");
    const saveBtn = keyBtns.find((b) => b.textContent === "Save")!;
    const cancelEditBtn = keyBtns.find((b) => b.textContent === "Cancel")!;
    const modSec = ollamaCard.querySelector(".divider")!;
    const limitsSec = ollamaCard.querySelector("section[aria-labelledby=ollama-limits-title]")!;

    assert.ok(ollamaCard.textContent.includes("Not set"));
    assert.equal(getKeyBtn.hidden, false);
    assert.equal(testBtn.hidden, true);
    assert.equal(replaceBtn.hidden, true);
    assert.equal(clearBtn.hidden, true);
    assert.equal(keyRow.hidden, false);
    assert.equal(saveBtn.disabled, true);
    assert.equal(modSec.hidden, true);
    assert.equal(limitsSec.hidden, true);

    getKeyBtn.click();
    assert.equal(calls.at(-1), "open:https://ollama.com/settings/keys");

    // Draft typing + IME Enter guard + Enter save + focus guard
    keyInput.focus();
    keyInput.value = "ol_synthetic_draft";
    keyInput.dispatchEvent(new FakeEvent("input", { bubbles: true }));
    assert.equal(calls.at(-1), "ollamaDraft:ol_synthetic_draft");

    view.update(makeState({ snapshot: offline, ollamaApiKeyDraft: "ol_synthetic_draft" }));
    assert.equal(saveBtn.disabled, false);
    const beforeIme = calls.length;
    keyInput.dispatchEvent(new FakeEvent("keydown", { bubbles: true, key: "Enter", isComposing: true }));
    keyInput.dispatchEvent(new FakeEvent("keydown", { bubbles: true, key: "Enter", keyCode: 229 }));
    assert.equal(calls.length, beforeIme);
    keyInput.dispatchEvent(new FakeEvent("keydown", { bubbles: true, key: "Enter" }));
    assert.equal(calls.at(-1), "saveOllamaKey");

    const configuredSnap: SettingsSnapshot = {
      ...loadActiveSnapshot(),
      config: {
        ...loadActiveSnapshot().config,
        providers: {
          ...loadActiveSnapshot().config.providers,
          ollama: {
            ...loadActiveSnapshot().config.providers.ollama,
            api_key_configured: true,
            api_key_hint: "ol_t...5678",
          },
        },
      },
      ollama_balance: {
        snapshot: {
          included: { balance_usd: 14.25, allowance_usd: 20.0, period_until: null },
          purchased_balance_usd: 5.5,
          plan_tier: "pro",
        },
        fetched_at_ms: 1000,
        next_allowed_poll_at_ms: 2000,
        last_error: null,
        last_attempt_at_ms: 1000,
        refreshing: false,
      },
    };
    view.update(makeState({ snapshot: configuredSnap, ollamaApiKeyDraft: "" }));
    assert.equal(keyInput.value, "ol_synthetic_draft", "focus guard preserves active typing");
    view.clearOllamaKeyInputDom();
    assert.equal(keyInput.value, "");

    assert.ok(ollamaCard.textContent.includes("ol_t...5678"));
    assert.equal(keyRow.hidden, true);
    assert.equal(getKeyBtn.hidden, true);
    assert.equal(testBtn.hidden, false);
    assert.equal(replaceBtn.hidden, false);
    assert.equal(clearBtn.hidden, false);
    assert.equal(modSec.hidden, false);
    assert.equal(limitsSec.hidden, false);
    assert.equal(limitsSec.querySelectorAll(".codex-limit").length, 2);

    // Disconnected sidecar hides Usage limits
    view.update(makeState({ snapshot: configuredSnap, sidecarStatus: "disconnected" }));
    assert.equal(limitsSec.hidden, true);
    view.update(makeState({ snapshot: configuredSnap, sidecarStatus: "connected" }));
    assert.equal(limitsSec.hidden, false);

    // Inline ok feedback vs status-line error feedback
    const inlineStatus = ollamaCard.querySelector(".prov-inline-status")!;
    const statusLine = ollamaCard.querySelector(".status-line")!;
    view.update(
      makeState({
        snapshot: configuredSnap,
        ollamaKeyFeedback: { tone: "ok", text: "Connected \u00b7 Ollama Cloud" },
      }),
    );
    assert.equal(inlineStatus.hidden, false);
    assert.equal(statusLine.hidden, true);

    view.update(
      makeState({
        snapshot: configuredSnap,
        ollamaKeyFeedback: { tone: "err", text: "Ollama API key was rejected" },
      }),
    );
    assert.equal(inlineStatus.hidden, true);
    assert.equal(statusLine.hidden, false);

    // Replace -> Escape / Cancel
    replaceBtn.click();
    assert.equal(calls.at(-1), "openOllamaKeyEdit");
    view.update(makeState({ snapshot: configuredSnap, ollamaKeyEditOpen: true }));
    assert.equal(keyRow.hidden, false);
    assert.equal(cancelEditBtn.hidden, false);
    keyInput.dispatchEvent(new FakeEvent("keydown", { bubbles: true, key: "Escape" }));
    assert.equal(calls.at(-1), "cancelOllamaKeyEdit");
    cancelEditBtn.click();
    assert.equal(calls.at(-1), "cancelOllamaKeyEdit");

    // 2-click Clear confirm
    view.update(makeState({ snapshot: configuredSnap, ollamaKeyEditOpen: false }));
    clearBtn.click();
    assert.equal(calls.at(-1), "toggleOllamaClear");
    view.update(makeState({ snapshot: configuredSnap, ollamaClearConfirmOpen: true }));
    const confirmRow = ollamaCard.querySelector(".confirm-row")!;
    assert.equal(confirmRow.hidden, false);
    const [confirmClearBtn, cancelClearBtn] = confirmRow.querySelectorAll("button");
    confirmClearBtn.click();
    cancelClearBtn.click();
    assert.deepEqual(calls.slice(-2), ["clearOllamaKey", "cancelOllamaClear"]);

    // 12 model chips (4 default checked: deepseek-v4.1-flash, gemma4:31b, glm-5.3, kimi-k3.1-pro) & 0-models Restore defaults
    const chips = ollamaCard.querySelectorAll(".m-chip");
    assert.equal(chips.length, 12);
    assert.equal(chips.filter((c) => c.getAttribute("aria-checked") === "true").length, 4);
    assert.equal(chips[1].getAttribute("aria-checked"), "true");
    assert.equal(chips[2].getAttribute("aria-checked"), "true");
    assert.equal(chips[3].getAttribute("aria-checked"), "true");
    assert.equal(chips[7].getAttribute("aria-checked"), "true");
    chips[0].click();
    assert.equal(calls.at(-1), "toggleOllamaModel:deepseek-v4-pro:0813");

    // Hovering/focusing Ollama chips renders "by <Publisher>" directly below .tip-title
    const tipEl = env.document.getElementById("model-tooltip")!;
    chips[6].dispatchEvent(new FakeEvent("mouseenter"));
    assert.equal(tipEl.classList.contains("visible"), true);
    assert.deepEqual(
      tipEl.children.map((c) => c.className),
      ["tip-title", "tip-sub", "tip-desc", "tip-meta num", "tip-price"],
    );
    assert.equal(tipEl.querySelector(".tip-sub")?.textContent, "by Tencent");
    chips[6].dispatchEvent(new FakeEvent("blur"));
    assert.equal(tipEl.classList.contains("visible"), false);

    chips[0].dispatchEvent(new FakeEvent("focus"));
    assert.equal(tipEl.classList.contains("visible"), true);
    assert.equal(tipEl.querySelector(".tip-sub")?.textContent, "by DeepSeek");
    chips[0].dispatchEvent(new FakeEvent("blur"));
    assert.equal(tipEl.classList.contains("visible"), false);

    // Canonical deepseek-v4.1-flash Ollama chip renders Ollama Cloud price card (.tip-price)
    chips[1].dispatchEvent(new FakeEvent("mouseenter"));
    assert.equal(tipEl.classList.contains("visible"), true);
    assert.equal(tipEl.querySelector(".tip-id")?.textContent, "deepseek-v4.1-flash");
    assert.ok(tipEl.querySelector(".tip-price")?.textContent.includes("$0.30"));
    assert.ok(tipEl.querySelector(".tip-price")?.textContent.includes("$1.20"));
    chips[1].dispatchEvent(new FakeEvent("mouseleave"));
    env.flushTimers();
    assert.equal(tipEl.classList.contains("visible"), false);

    const pausedOllama: SettingsSnapshot = {
      ...configuredSnap,
      config: {
        ...configuredSnap.config,
        providers: {
          ...configuredSnap.config.providers,
          ollama: { ...configuredSnap.config.providers.ollama, enabled_models: [] },
        },
      },
    };
    view.update(makeState({ snapshot: pausedOllama }));
    const zeroBox = ollamaCard.querySelector(".zero-models-note")!;
    assert.equal(zeroBox.hidden, false);
    zeroBox.querySelector("button")!.click();
    assert.equal(calls.at(-1), "restoreOllamaDefaults");

    tooltip.destroy();
  });

});
