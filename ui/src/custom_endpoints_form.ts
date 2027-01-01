import {
  getCustomEndpointPresets,
  type CustomEndpointsActions,
} from "./custom_endpoints_actions.ts";
import {
  BASE_URL_HINT_DEFAULT,
  validateCustomEndpointUrlClient,
} from "./custom_endpoints_decoders.ts";
import { el } from "./dom.ts";
import { isWriteInFlight } from "./state.ts";
import type { AppState, CustomEndpointDraftState } from "./types.ts";

const PROMOTED_PRESET_IDS = new Set<string>(["deepseek"]);

export interface CustomEndpointFormController {
  root: HTMLElement;
  update: (
    state: AppState,
    form: CustomEndpointDraftState | null,
    writeBusy: boolean,
    promotedPreset?: string | null,
  ) => void;
  clearKeyInputDom: () => void;
  focusInitialField: (mode: "add" | "edit") => void;
}

export function createCustomEndpointFormCard(deps: {
  actions: CustomEndpointsActions;
  getState: () => AppState | null;
  canCall?: () => boolean;
}): CustomEndpointFormController {
  const { actions, getState, canCall: canCallFn } = deps;
  const formCard = el("section", "card prov-card ce-form-card");
  formCard.setAttribute("data-provider", "custom-endpoints-form");
  formCard.hidden = true;

  let formBuiltKey = "";
  let lastPresetsSig = "";
  let lastFocusKey = "";
  let activeKeyInputEl: HTMLInputElement | null = null;
  let presetBtnMap = new Map<string, HTMLButtonElement>();
  let lastPromotedPreset: string | null = null;
  let lastLayoutMode: "std" | "ds" = "std";
  let formEls: {
    hdr: HTMLElement;
    titleEl: HTMLElement;
    presetsRow: HTMLElement;
    formEl: HTMLFormElement;
    nameField: HTMLElement;
    urlField: HTMLElement;
    keyField: HTMLElement;
    keyLabel: HTMLElement;
    nameInput: HTMLInputElement;
    urlInput: HTMLInputElement;
    urlHint: HTMLElement;
    keyInput: HTMLInputElement;
    keyPortalBtn: HTMLButtonElement;
    clearKeyWrap: HTMLElement;
    clearKeyCheckbox: HTMLInputElement;
    advDetails: HTMLDetailsElement;
    advSummary: HTMLElement;
    advBody: HTMLElement;
    echoRow: HTMLElement;
    effortRow: HTMLElement;
    sessionField: HTMLElement;
    actRow: HTMLElement;
    echoCheckbox: HTMLInputElement;
    effortCheckbox: HTMLInputElement;
    sessionHeaderInput: HTMLInputElement;
    testBtn: HTMLButtonElement;
    saveBtn: HTMLButtonElement;
    cancelBtn: HTMLButtonElement;
    feedbackEl: HTMLElement;
  } | null = null;

  const syncFormStaticDom = (
    state: AppState,
    form: CustomEndpointDraftState,
    writeBusy: boolean,
    promotedPreset: string | null,
  ): void => {
    if (!formEls) return;
    const canCall =
      state.connected &&
      !state.standalone &&
      state.sidecarStatus !== "session_expired" &&
      (canCallFn ? canCallFn() : true);
    const endpoints = state.snapshot?.config.providers.custom_endpoints ?? [];
    const existing =
      form.mode === "edit" && form.editingId
        ? endpoints.find((e) => e.id === form.editingId)
        : undefined;
    const presets = getCustomEndpointPresets(state);
    const activePreset = form.preset ? presets.find((p) => p.id === form.preset) ?? null : null;
    const isStreamlinedDeepSeek =
      form.mode === "add" && form.preset === "deepseek" && promotedPreset === "deepseek";

    formCard.classList.toggle("is-promoted-deepseek", isStreamlinedDeepSeek);
    formEls.hdr.hidden = isStreamlinedDeepSeek;
    formEls.titleEl.textContent =
      form.mode === "edit"
        ? `Edit ${existing?.name ?? form.editingId ?? "Endpoint"}`
        : "Add OpenAI-Compatible Endpoint";

    // Relocate Display name + Base URL inside collapsed disclosure for streamlined DeepSeek setup.
    const nextLayoutMode: "std" | "ds" = isStreamlinedDeepSeek ? "ds" : "std";
    if (nextLayoutMode !== lastLayoutMode) {
      lastLayoutMode = nextLayoutMode;
      if (isStreamlinedDeepSeek) {
        formEls.advBody.replaceChildren(
          formEls.nameField,
          formEls.urlField,
          formEls.echoRow,
          formEls.effortRow,
          formEls.sessionField,
        );
        formEls.formEl.replaceChildren(
          formEls.keyField,
          formEls.advDetails,
          formEls.actRow,
          formEls.feedbackEl,
        );
      } else {
        formEls.advBody.replaceChildren(
          formEls.echoRow,
          formEls.effortRow,
          formEls.sessionField,
        );
        formEls.formEl.replaceChildren(
          formEls.nameField,
          formEls.urlField,
          formEls.keyField,
          formEls.advDetails,
          formEls.actRow,
          formEls.feedbackEl,
        );
      }
    }

    formEls.keyLabel.textContent = isStreamlinedDeepSeek
      ? "DeepSeek API key"
      : "API key (optional for loopback)";
    formEls.advSummary.textContent = isStreamlinedDeepSeek
      ? "Endpoint & advanced"
      : "Advanced capabilities";

    // Filter out promoted presets (e.g. DeepSeek) from the generic Add preset bar,
    // and hide the bar completely when in edit/streamlined mode or when 0 generic presets remain.
    const genericPresets = presets.filter((p) => !PROMOTED_PRESET_IDS.has(p.id));
    const showPresets =
      form.mode !== "edit" && !isStreamlinedDeepSeek && genericPresets.length > 0;
    formEls.presetsRow.hidden = !showPresets;
    if (showPresets) {
      const presetsSig = genericPresets.map((p) => `${p.id}:${p.name}`).join("|");
      if (presetsSig !== lastPresetsSig || presetBtnMap.size === 0) {
        lastPresetsSig = presetsSig;
        presetBtnMap = new Map<string, HTMLButtonElement>();
        const presetBtns: HTMLButtonElement[] = [];

        const customPresetBtn = el("button", "btn btn-sm ce-preset-btn", "Custom");
        customPresetBtn.type = "button";
        customPresetBtn.addEventListener("click", () => {
          actions.selectPreset(null);
          const next = getState()?.customEndpointForm;
          if (next && formEls) {
            formEls.nameInput.value = next.name;
            formEls.urlInput.value = next.baseUrl;
          }
        });
        presetBtnMap.set("__custom__", customPresetBtn);
        presetBtns.push(customPresetBtn);

        for (const preset of genericPresets) {
          const btn = el("button", "btn btn-sm ce-preset-btn", preset.name);
          btn.type = "button";
          btn.addEventListener("click", () => {
            actions.selectPreset(preset.id);
            const next = getState()?.customEndpointForm;
            if (next && formEls) {
              formEls.nameInput.value = next.name;
              formEls.urlInput.value = next.baseUrl;
            }
          });
          presetBtnMap.set(preset.id, btn);
          presetBtns.push(btn);
        }
        formEls.presetsRow.replaceChildren(...presetBtns);
      }

      const presetDisabled = !canCall || writeBusy || form.testing;
      for (const [key, btn] of presetBtnMap.entries()) {
        const pressed = key === "__custom__" ? form.preset === null : form.preset === key;
        btn.setAttribute("aria-pressed", String(pressed));
        btn.disabled = presetDisabled;
      }
    } else if (presetBtnMap.size > 0) {
      lastPresetsSig = "";
      presetBtnMap.clear();
      formEls.presetsRow.replaceChildren();
    }

    if (document.activeElement !== formEls.nameInput && formEls.nameInput.value !== form.name) {
      formEls.nameInput.value = form.name;
    }
    if (document.activeElement !== formEls.urlInput && formEls.urlInput.value !== form.baseUrl) {
      formEls.urlInput.value = form.baseUrl;
    }
    if (document.activeElement !== formEls.keyInput && formEls.keyInput.value !== form.apiKey) {
      formEls.keyInput.value = form.apiKey;
    }

    formEls.nameInput.disabled = !canCall || writeBusy || form.mode === "edit";
    formEls.nameInput.title =
      form.mode === "edit" ? "Endpoint name and routing ID are locked after creation" : "";
    formEls.urlInput.disabled = !canCall || writeBusy;
    formEls.keyInput.disabled = !canCall || writeBusy || form.clearApiKey;
    formEls.keyInput.placeholder =
      form.mode === "edit" && existing?.api_key_configured
        ? "Leave blank to keep stored key, or paste new key"
        : isStreamlinedDeepSeek
          ? "Paste DeepSeek API key"
          : "Optional bearer token (stored in 0600 auth file)";
    if (activePreset?.key_portal_url) {
      formEls.keyPortalBtn.hidden = false;
      formEls.keyPortalBtn.title = activePreset.key_portal_url;
      formEls.keyPortalBtn.onclick = () => {
        actions.openKeyPortal(
          activePreset.key_portal_url!,
          activePreset.key_portal_display ?? activePreset.key_portal_url!,
        );
      };
    } else {
      formEls.keyPortalBtn.hidden = true;
      formEls.keyPortalBtn.onclick = null;
    }

    const showClearToggle = form.mode === "edit" && existing?.api_key_configured === true;
    formEls.clearKeyWrap.hidden = !showClearToggle;
    formEls.clearKeyCheckbox.checked = form.clearApiKey;
    formEls.clearKeyCheckbox.disabled = !canCall || writeBusy;

    const urlTrimmed = form.baseUrl.trim();
    if (!urlTrimmed) {
      formEls.urlHint.className = "ce-hint";
      formEls.urlHint.textContent = BASE_URL_HINT_DEFAULT;
      formEls.urlInput.setAttribute("aria-invalid", "false");
    } else {
      const check = validateCustomEndpointUrlClient(urlTrimmed);
      formEls.urlHint.className = check.valid ? "ce-hint" : "ce-hint is-err";
      formEls.urlHint.textContent = check.message;
      formEls.urlInput.setAttribute("aria-invalid", check.valid ? "false" : "true");
    }

    formEls.advDetails.open = form.advancedOpen;
    formEls.echoCheckbox.checked = form.reasoningEchoEnabled;
    formEls.echoCheckbox.disabled = !canCall || writeBusy;
    formEls.effortCheckbox.checked = form.reasoningEffortEnabled;
    formEls.effortCheckbox.disabled = !canCall || writeBusy;
    if (
      document.activeElement !== formEls.sessionHeaderInput &&
      formEls.sessionHeaderInput.value !== form.sessionIdHeader
    ) {
      formEls.sessionHeaderInput.value = form.sessionIdHeader;
    }
    formEls.sessionHeaderInput.disabled = !canCall || writeBusy;

    formEls.testBtn.textContent = form.testing ? "Testing\u2026" : "Test Connection";
    formEls.testBtn.disabled = !canCall || writeBusy || form.testing || !urlTrimmed;
    formEls.saveBtn.textContent = state.customEndpointBusy
      ? "Saving\u2026"
      : "Save & Fetch Models";
    formEls.saveBtn.disabled = !canCall || writeBusy || form.testing || !urlTrimmed;
    formEls.cancelBtn.disabled = writeBusy;

    if (form.feedback && form.feedback.text) {
      formEls.feedbackEl.className = `status-line ${form.feedback.tone}`;
      formEls.feedbackEl.textContent = form.feedback.text;
      formEls.feedbackEl.hidden = false;
    } else {
      formEls.feedbackEl.textContent = "";
      formEls.feedbackEl.hidden = true;
    }
  };

  const ensureFormMounted = (form: CustomEndpointDraftState): void => {
    const key = `${form.mode}:${form.editingId ?? "new"}`;
    if (formEls && formBuiltKey === key) return;
    formBuiltKey = key;
    lastPresetsSig = "";
    lastLayoutMode = "std";
    presetBtnMap.clear();

    const hdr = el("div", "prov-hdr");
    const provId = el("div", "prov-id");
    const titleEl = el("h3", "prov-title", "Add OpenAI-Compatible Endpoint");
    provId.append(titleEl);
    hdr.append(provId);

    const presetsGroup = el("div", "ce-presets-row");
    presetsGroup.setAttribute("role", "group");
    presetsGroup.setAttribute("aria-label", "Quick presets");

    const formEl = el("form", "ce-form");
    formEl.setAttribute("novalidate", "");

    const nameField = el("div", "ce-field");
    const nameLabel = el("label", "ce-label", "Display name");
    nameLabel.setAttribute("for", "ce-name");
    const nameInput = el("input", "inp");
    nameInput.id = "ce-name";
    nameInput.type = "text";
    nameInput.autocomplete = "off";
    nameInput.placeholder = "e.g. LiteLLM, vLLM, Local Gateway";
    nameField.append(nameLabel, nameInput);

    const urlField = el("div", "ce-field");
    const urlLabel = el("label", "ce-label", "Base URL");
    urlLabel.setAttribute("for", "ce-url");
    const urlInput = el("input", "inp mono");
    urlInput.id = "ce-url";
    urlInput.type = "url";
    urlInput.autocomplete = "off";
    urlInput.spellcheck = false;
    urlInput.placeholder = "https://gateway.example.com/v1 or http://127.0.0.1:4000";
    const urlHint = el("div", "ce-hint", BASE_URL_HINT_DEFAULT);
    urlHint.id = "ce-url-hint";
    urlInput.setAttribute("aria-describedby", "ce-url-hint");
    urlField.append(urlLabel, urlInput, urlHint);

    const keyField = el("div", "ce-field");
    const keyLabelRow = el("div", "ce-label-row");
    const keyLabel = el("label", "ce-label", "API key (optional for loopback)");
    keyLabel.setAttribute("for", "ce-key");
    const keyPortalBtn = el("button", "lnk", "Get API key \u2197");
    keyPortalBtn.type = "button";
    keyPortalBtn.hidden = true;
    keyLabelRow.append(keyLabel, keyPortalBtn);

    const keyInput = el("input", "inp mono");
    keyInput.id = "ce-key";
    keyInput.type = "password";
    keyInput.autocomplete = "off";
    keyInput.spellcheck = false;
    activeKeyInputEl = keyInput;

    const clearKeyWrap = el("label", "ce-check-row");
    clearKeyWrap.hidden = true;
    const clearKeyCheckbox = el("input");
    clearKeyCheckbox.type = "checkbox";
    clearKeyCheckbox.id = "ce-clear-key";
    clearKeyWrap.append(clearKeyCheckbox, el("span", null, "Clear stored API key"));
    keyField.append(keyLabelRow, keyInput, clearKeyWrap);

    const advDetails = el("details", "ce-adv-details");
    const advSummary = el("summary", "ce-adv-summary", "Advanced capabilities");
    const advBody = el("div", "ce-adv-body");

    const echoRow = el("label", "ce-check-row");
    const echoCheckbox = el("input");
    echoCheckbox.id = "ce-cap-echo";
    echoCheckbox.type = "checkbox";
    echoRow.append(
      echoCheckbox,
      el("span", null, "Echo reasoning_content on multi-turn tool calls (DeepSeek Reasoner)"),
    );

    const effortRow = el("label", "ce-check-row");
    const effortCheckbox = el("input");
    effortCheckbox.id = "ce-cap-effort";
    effortCheckbox.type = "checkbox";
    effortRow.append(effortCheckbox, el("span", null, "Send reasoning_effort parameter"));

    const sessionField = el("div", "ce-field");
    const sessionLabel = el("label", "ce-label", "Session ID header");
    sessionLabel.setAttribute("for", "ce-session-header");
    const sessionHeaderInput = el("input", "text-input");
    sessionHeaderInput.id = "ce-session-header";
    sessionHeaderInput.type = "text";
    sessionHeaderInput.placeholder = "x-session-id (leave empty to disable)";
    sessionHeaderInput.autocomplete = "off";
    sessionHeaderInput.spellcheck = false;
    const sessionHint = el(
      "div",
      "ce-hint",
      "Sent with each request for cache stickiness. Leave empty to disable.",
    );
    sessionField.append(sessionLabel, sessionHeaderInput, sessionHint);

    advBody.append(echoRow, effortRow, sessionField);
    advDetails.append(advSummary, advBody);

    const actRow = el("div", "act-row ce-form-actions");
    const testBtn = el("button", "btn btn-sm", "Test Connection");
    testBtn.id = "ce-test-btn";
    testBtn.type = "button";
    const saveBtn = el("button", "btn btn-primary btn-sm", "Save & Fetch Models");
    saveBtn.id = "ce-save-btn";
    saveBtn.type = "submit";
    const cancelBtn = el("button", "btn btn-sm", "Cancel");
    cancelBtn.id = "ce-cancel-btn";
    cancelBtn.type = "button";
    actRow.append(testBtn, saveBtn, cancelBtn);

    const feedbackEl = el("div", "status-line");
    feedbackEl.setAttribute("role", "status");
    feedbackEl.hidden = true;

    formEl.append(nameField, urlField, keyField, advDetails, actRow, feedbackEl);
    formCard.replaceChildren(hdr, presetsGroup, formEl);

    formEls = {
      hdr,
      titleEl,
      presetsRow: presetsGroup,
      formEl,
      nameField,
      urlField,
      keyField,
      keyLabel,
      nameInput,
      urlInput,
      urlHint,
      keyInput,
      keyPortalBtn,
      clearKeyWrap,
      clearKeyCheckbox,
      advDetails,
      advSummary,
      advBody,
      echoRow,
      effortRow,
      sessionField,
      actRow,
      echoCheckbox,
      effortCheckbox,
      sessionHeaderInput,
      testBtn,
      saveBtn,
      cancelBtn,
      feedbackEl,
    };

    const refreshLiveForm = (): void => {
      const state = getState();
      if (state?.customEndpointForm) {
        syncFormStaticDom(state, state.customEndpointForm, isWriteInFlight(state), lastPromotedPreset);
      }
    };

    formCard.addEventListener("keydown", (event) => {
      if (event.key !== "Escape") return;
      const state = getState();
      if (!state?.customEndpointForm || isWriteInFlight(state)) return;
      event.preventDefault();
      event.stopPropagation();
      actions.cancelForm();
    });

    nameInput.addEventListener("input", () => {
      actions.updateDraft({ name: nameInput.value, feedback: null });
      refreshLiveForm();
    });
    urlInput.addEventListener("input", () => {
      actions.updateDraft({ baseUrl: urlInput.value, feedback: null });
      refreshLiveForm();
    });
    keyInput.addEventListener("input", () => {
      actions.updateDraft({ apiKey: keyInput.value, feedback: null });
      refreshLiveForm();
    });
    clearKeyCheckbox.addEventListener("change", () => {
      actions.updateDraft({
        clearApiKey: clearKeyCheckbox.checked,
        ...(clearKeyCheckbox.checked ? { apiKey: "" } : {}),
        feedback: null,
      });
      if (clearKeyCheckbox.checked) keyInput.value = "";
      refreshLiveForm();
    });
    advDetails.addEventListener("toggle", () => {
      actions.updateDraft({ advancedOpen: advDetails.open });
    });
    echoCheckbox.addEventListener("change", () => {
      actions.updateDraft({ reasoningEchoEnabled: echoCheckbox.checked });
    });
    effortCheckbox.addEventListener("change", () => {
      actions.updateDraft({ reasoningEffortEnabled: effortCheckbox.checked });
    });
    sessionHeaderInput.addEventListener("input", () => {
      actions.updateDraft({ sessionIdHeader: sessionHeaderInput.value, feedback: null });
    });
    testBtn.addEventListener("click", () => {
      void actions.testDraftConnection();
    });
    cancelBtn.addEventListener("click", () => {
      actions.cancelForm();
    });
    saveBtn.addEventListener("click", (event) => {
      event.preventDefault();
      void actions.saveDraftAndDiscover();
    });
    formEl.addEventListener("submit", (event) => {
      event.preventDefault();
      void actions.saveDraftAndDiscover();
    });
  };

  return {
    root: formCard,
    update: (state, form, writeBusy, promotedPreset = null) => {
      lastPromotedPreset = promotedPreset;
      if (form) {
        const isStreamlinedDeepSeek =
          form.mode === "add" && form.preset === "deepseek" && promotedPreset === "deepseek";
        const key = `${form.mode}:${form.editingId ?? "new"}:${isStreamlinedDeepSeek ? "ds" : "std"}`;
        ensureFormMounted(form);
        formCard.hidden = false;
        syncFormStaticDom(state, form, writeBusy, promotedPreset);
        if (lastFocusKey !== key) {
          lastFocusKey = key;
          if (isStreamlinedDeepSeek) {
            formEls?.keyInput.focus();
          } else if (form.mode === "edit") {
            formEls?.urlInput.focus();
          } else {
            formEls?.nameInput.focus();
          }
        }
      } else {
        formCard.hidden = true;
        formBuiltKey = "";
        lastFocusKey = "";
        if (activeKeyInputEl) {
          activeKeyInputEl.value = "";
        }
      }
    },
    clearKeyInputDom: () => {
      if (activeKeyInputEl) {
        activeKeyInputEl.value = "";
      }
    },
    focusInitialField: (mode) => {
      if (mode === "edit") {
        formEls?.urlInput.focus();
      } else {
        formEls?.nameInput.focus();
      }
    },
  };
}
