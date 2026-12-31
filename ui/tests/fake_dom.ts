export interface FakeRect {
  left: number;
  top: number;
  right: number;
  bottom: number;
  width: number;
  height: number;
}

export interface FakeEventInit {
  bubbles?: boolean;
  key?: string;
  altKey?: boolean;
  ctrlKey?: boolean;
  metaKey?: boolean;
  isComposing?: boolean;
  keyCode?: number;
  relatedTarget?: FakeNode | null;
  oldState?: string;
  newState?: string;
}

export class FakeEvent {
  type: string;
  bubbles: boolean;
  key: string;
  altKey: boolean;
  ctrlKey: boolean;
  metaKey: boolean;
  isComposing: boolean;
  keyCode: number;
  relatedTarget: FakeNode | null;
  oldState: string;
  newState: string;
  target: FakeNode | null;
  currentTarget: FakeNode | null;
  defaultPrevented: boolean;
  propagationStopped: boolean;

  constructor(type: string, init: FakeEventInit = {}) {
    this.type = type;
    this.bubbles = init.bubbles ?? false;
    this.key = init.key ?? "";
    this.altKey = init.altKey ?? false;
    this.ctrlKey = init.ctrlKey ?? false;
    this.metaKey = init.metaKey ?? false;
    this.isComposing = init.isComposing ?? false;
    this.keyCode = init.keyCode ?? 0;
    this.relatedTarget = init.relatedTarget ?? null;
    this.oldState = init.oldState ?? "";
    this.newState = init.newState ?? "";
    this.target = null;
    this.currentTarget = null;
    this.defaultPrevented = false;
    this.propagationStopped = false;
  }

  stopPropagation(): void {
    this.propagationStopped = true;
  }

  preventDefault(): void {
    this.defaultPrevented = true;
  }
}

export interface FakeEventListenerOptions {
  capture?: boolean;
  passive?: boolean;
  once?: boolean;
}

type EventListenerFn = (event: FakeEvent) => void;

interface StoredListener {
  fn: EventListenerFn;
  capture: boolean;
  once: boolean;
}

function normalizeCapture(options?: boolean | FakeEventListenerOptions): boolean {
  return typeof options === "boolean" ? options : Boolean(options?.capture);
}

interface SimpleSelector {
  tag: string | null;
  id: string | null;
  classes: string[];
  attrs: Array<{ name: string; value: string | null }>;
  pseudos: string[];
}

interface SelectorPart {
  combinator: " " | ">" | null;
  simple: SimpleSelector;
}

function parseSimpleSelector(raw: string): SimpleSelector {
  const result: SimpleSelector = { tag: null, id: null, classes: [], attrs: [], pseudos: [] };
  let i = 0;
  const len = raw.length;
  while (i < len) {
    const ch = raw[i];
    if (ch === "#") {
      let j = i + 1;
      while (j < len && /[^\s.#\[:]/.test(raw[j])) j += 1;
      result.id = raw.slice(i + 1, j);
      i = j;
    } else if (ch === ".") {
      let j = i + 1;
      while (j < len && /[^\s.#\[:]/.test(raw[j])) j += 1;
      result.classes.push(raw.slice(i + 1, j));
      i = j;
    } else if (ch === ":") {
      let j = i + 1;
      while (j < len && /[^\s.#\[:]/.test(raw[j])) j += 1;
      const pseudo = raw.slice(i + 1, j);
      if (pseudo) {
        result.pseudos.push(pseudo);
      }
      i = j;
    } else if (ch === "[") {
      const close = raw.indexOf("]", i + 1);
      if (close === -1) break;
      const body = raw.slice(i + 1, close).trim();
      const eq = body.indexOf("=");
      if (eq === -1) {
        result.attrs.push({ name: body, value: null });
      } else {
        const name = body.slice(0, eq).trim();
        let val = body.slice(eq + 1).trim();
        if (
          (val.startsWith('"') && val.endsWith('"')) ||
          (val.startsWith("'") && val.endsWith("'"))
        ) {
          val = val.slice(1, -1);
        }
        result.attrs.push({ name, value: val });
      }
      i = close + 1;
    } else {
      let j = i;
      while (j < len && /[^\s.#\[:]/.test(raw[j])) j += 1;
      const tag = raw.slice(i, j);
      if (tag && tag !== "*") {
        result.tag = tag.toLowerCase();
      }
      i = j;
    }
  }
  return result;
}

function parseComplexSelector(raw: string): SelectorPart[] {
  const parts: SelectorPart[] = [];
  const tokens: string[] = [];
  let buf = "";
  let inBracket = false;
  for (let i = 0; i < raw.length; i += 1) {
    const ch = raw[i];
    if (ch === "[") inBracket = true;
    else if (ch === "]") inBracket = false;
    if (!inBracket && ch === ">") {
      if (buf.trim()) tokens.push(buf.trim());
      tokens.push(">");
      buf = "";
    } else if (!inBracket && /\s/.test(ch)) {
      if (buf.trim()) tokens.push(buf.trim());
      buf = "";
    } else {
      buf += ch;
    }
  }
  if (buf.trim()) tokens.push(buf.trim());

  let nextCombinator: " " | ">" | null = null;
  for (const tok of tokens) {
    if (tok === ">") {
      nextCombinator = ">";
    } else {
      parts.push({
        combinator: parts.length === 0 ? null : (nextCombinator ?? " "),
        simple: parseSimpleSelector(tok),
      });
      nextCombinator = null;
    }
  }
  return parts;
}

function matchesSimple(el: FakeElement, sel: SimpleSelector): boolean {
  if (sel.tag !== null && el.tagName.toLowerCase() !== sel.tag) {
    return false;
  }
  if (sel.id !== null && el.id !== sel.id) {
    return false;
  }
  for (const cls of sel.classes) {
    if (!el.classList.contains(cls)) return false;
  }
  for (const attr of sel.attrs) {
    const actual = el.getAttribute(attr.name);
    if (actual === null) return false;
    if (attr.value !== null && actual !== attr.value) return false;
  }
  for (const pseudo of sel.pseudos) {
    if (pseudo === "popover-open") {
      if (!el._popoverOpen) return false;
    } else {
      return false;
    }
  }
  return true;
}

function matchesComplex(el: FakeElement, parts: SelectorPart[]): boolean {
  if (parts.length === 0) return false;
  if (!matchesSimple(el, parts[parts.length - 1].simple)) return false;

  const matchFrom = (node: FakeElement, idx: number): boolean => {
    if (idx === 0) return true;
    const comb = parts[idx].combinator;
    const targetSimple = parts[idx - 1].simple;
    if (comb === ">") {
      const parent = node.parentNode;
      if (!(parent instanceof FakeElement)) return false;
      return matchesSimple(parent, targetSimple) && matchFrom(parent, idx - 1);
    }
    let cur = node.parentNode;
    while (cur !== null) {
      if (cur instanceof FakeElement && matchesSimple(cur, targetSimple)) {
        if (matchFrom(cur, idx - 1)) return true;
      }
      cur = cur.parentNode;
    }
    return false;
  };

  return matchFrom(el, parts.length - 1);
}

function matchesSelectorList(el: FakeElement, selector: string): boolean {
  const branches = selector
    .split(",")
    .map((s) => s.trim())
    .filter((s) => s.length > 0);
  return branches.some((b) => matchesComplex(el, parseComplexSelector(b)));
}

export class FakeNode {
  parentNode: FakeNode | null;
  childNodes: FakeNode[];
  ownerDocument: FakeDocument | null;
  private listeners: Map<string, StoredListener[]>;

  constructor(ownerDocument: FakeDocument | null = null) {
    this.parentNode = null;
    this.childNodes = [];
    this.ownerDocument = ownerDocument;
    this.listeners = new Map();
  }

  get children(): FakeElement[] {
    return this.childNodes.filter((n): n is FakeElement => n instanceof FakeElement);
  }

  get textContent(): string {
    return this.childNodes.map((n) => n.textContent).join("");
  }

  set textContent(value: string | null) {
    for (const child of this.childNodes) {
      child.parentNode = null;
    }
    this.childNodes = [];
    const str = value === null || value === undefined ? "" : String(value);
    if (str.length > 0) {
      const txt = new FakeText(str, this.ownerDocument);
      txt.parentNode = this;
      this.childNodes.push(txt);
    }
  }

  appendChild<T extends FakeNode>(node: T): T {
    if (node instanceof FakeDocumentFragment) {
      const moved = [...node.childNodes];
      node.childNodes = [];
      for (const child of moved) {
        child.parentNode = null;
        this.appendChild(child);
      }
      return node;
    }
    if (node.parentNode) {
      node.remove();
    }
    node.parentNode = this;
    if (this.ownerDocument && !node.ownerDocument) {
      node.ownerDocument = this.ownerDocument;
    }
    this.childNodes.push(node);
    return node;
  }

  append(...items: Array<FakeNode | string | number>): void {
    for (const item of items) {
      if (item instanceof FakeNode) {
        this.appendChild(item);
      } else {
        this.appendChild(new FakeText(String(item), this.ownerDocument));
      }
    }
  }

  replaceChildren(...items: Array<FakeNode | string | number>): void {
    for (const child of this.childNodes) {
      child.parentNode = null;
    }
    this.childNodes = [];
    this.append(...items);
  }

  remove(): void {
    if (!this.parentNode) return;
    const idx = this.parentNode.childNodes.indexOf(this);
    if (idx !== -1) {
      this.parentNode.childNodes.splice(idx, 1);
    }
    this.parentNode = null;
  }

  contains(target: FakeNode | null | undefined): boolean {
    let cur: FakeNode | null | undefined = target;
    while (cur) {
      if (cur === this) return true;
      cur = cur.parentNode;
    }
    return false;
  }

  addEventListener(
    type: string,
    fn: EventListenerFn,
    options?: boolean | FakeEventListenerOptions,
  ): void {
    const capture = normalizeCapture(options);
    const once = typeof options === "object" && options !== null ? Boolean(options.once) : false;
    let list = this.listeners.get(type);
    if (!list) {
      list = [];
      this.listeners.set(type, list);
    }
    if (!list.some((entry) => entry.fn === fn && entry.capture === capture)) {
      list.push({ fn, capture, once });
    }
  }

  removeEventListener(
    type: string,
    fn: EventListenerFn,
    options?: boolean | FakeEventListenerOptions,
  ): void {
    const capture = normalizeCapture(options);
    const list = this.listeners.get(type);
    if (!list) return;
    const idx = list.findIndex((entry) => entry.fn === fn && entry.capture === capture);
    if (idx !== -1) {
      list.splice(idx, 1);
    }
  }

  private invokeListeners(
    node: FakeNode,
    event: FakeEvent,
    phaseFilter: "capture" | "target" | "bubble",
  ): void {
    const rawList = node.listeners.get(event.type);
    if (!rawList || rawList.length === 0) return;
    const matching = rawList.filter((entry) =>
      phaseFilter === "target"
        ? true
        : phaseFilter === "capture"
          ? entry.capture
          : !entry.capture,
    );
    if (matching.length === 0) return;
    event.currentTarget = node;
    for (const entry of matching) {
      if (entry.once) {
        node.removeEventListener(event.type, entry.fn, entry.capture);
      }
      entry.fn(event);
    }
  }

  dispatchEvent(event: FakeEvent): boolean {
    event.target = this;
    const ancestors: FakeNode[] = [];
    let p = this.parentNode;
    while (p !== null) {
      ancestors.push(p);
      p = p.parentNode;
    }
    ancestors.reverse();

    // 1. Capture phase (top-down from root to parent)
    for (const node of ancestors) {
      if (event.propagationStopped) break;
      this.invokeListeners(node, event, "capture");
    }

    // 2. Target phase
    if (!event.propagationStopped) {
      this.invokeListeners(this, event, "target");
    }

    // 3. Bubble phase (bottom-up from parent to root)
    if (event.bubbles && !event.propagationStopped) {
      for (let i = ancestors.length - 1; i >= 0; i -= 1) {
        if (event.propagationStopped) break;
        this.invokeListeners(ancestors[i], event, "bubble");
      }
    }

    event.currentTarget = null;
    return !event.defaultPrevented;
  }

  querySelectorAll(selector: string): FakeElement[] {
    const out: FakeElement[] = [];
    const visit = (node: FakeNode) => {
      for (const child of node.childNodes) {
        if (child instanceof FakeElement) {
          if (matchesSelectorList(child, selector)) {
            out.push(child);
          }
          visit(child);
        }
      }
    };
    visit(this);
    return out;
  }

  querySelector(selector: string): FakeElement | null {
    return this.querySelectorAll(selector)[0] ?? null;
  }
}

export class FakeText extends FakeNode {
  data: string;

  constructor(data: string, ownerDocument: FakeDocument | null = null) {
    super(ownerDocument);
    this.data = data;
  }

  override get textContent(): string {
    return this.data;
  }

  override set textContent(value: string | null) {
    this.data = value === null || value === undefined ? "" : String(value);
  }
}

export class FakeDocumentFragment extends FakeNode {
  constructor(ownerDocument: FakeDocument | null = null) {
    super(ownerDocument);
  }
}

export class FakeElement extends FakeNode {
  tagName: string;
  namespaceURI: string | null;
  checked: boolean;
  value: string;
  placeholder: string;
  autocomplete: string;
  spellcheck: boolean;
  scrollTop: number;
  clientWidth: number;
  style: Record<string, string> & {
    setProperty: (k: string, v: string) => void;
    getPropertyValue: (k: string) => string;
  };
  rect: FakeRect;
  readonly classList: {
    add: (...tokens: string[]) => void;
    remove: (...tokens: string[]) => void;
    contains: (token: string) => boolean;
    toggle: (token: string, force?: boolean) => boolean;
  };
  readonly dataset: Record<string, string | undefined>;
  private attrs: Map<string, string>;
  _popoverOpen: boolean;

  constructor(
    tag: string,
    ownerDocument: FakeDocument | null = null,
    namespaceURI: string | null = null,
  ) {
    super(ownerDocument);
    this.tagName = namespaceURI ? tag : tag.toUpperCase();
    this.namespaceURI = namespaceURI;
    this.checked = false;
    this.value = "";
    this.placeholder = "";
    this.autocomplete = "";
    this.spellcheck = false;
    this.scrollTop = 0;
    this.clientWidth = 0;
    this.attrs = new Map();
    this._popoverOpen = false;
    this.rect = { left: 0, top: 0, right: 100, bottom: 30, width: 100, height: 30 };

    const attrsMap = this.attrs;
    const toDataAttr = (prop: string): string =>
      `data-${prop.replace(/[A-Z]/g, (m) => `-${m.toLowerCase()}`)}`;
    this.dataset = new Proxy<Record<string, string | undefined>>(
      {},
      {
        get(_target, prop) {
          if (typeof prop !== "string") return undefined;
          return attrsMap.get(toDataAttr(prop));
        },
        set(_target, prop, value) {
          if (typeof prop !== "string") return true;
          if (value === undefined) {
            attrsMap.delete(toDataAttr(prop));
          } else {
            attrsMap.set(toDataAttr(prop), String(value));
          }
          return true;
        },
        deleteProperty(_target, prop) {
          if (typeof prop === "string") {
            attrsMap.delete(toDataAttr(prop));
          }
          return true;
        },
      },
    );

    const styleObj = {
      setProperty(k: string, v: string): void {
        (styleObj as Record<string, unknown>)[k] = v;
      },
      getPropertyValue(k: string): string {
        const val = (styleObj as Record<string, unknown>)[k];
        return typeof val === "string" ? val : "";
      },
    } as FakeElement["style"];
    this.style = styleObj;

    this.classList = {
      add: (...tokens: string[]) => {
        const set = new Set(this.getClassTokens());
        for (const t of tokens) {
          if (t) set.add(t);
        }
        this.className = [...set].join(" ");
      },
      remove: (...tokens: string[]) => {
        const set = new Set(this.getClassTokens());
        for (const t of tokens) {
          set.delete(t);
        }
        this.className = [...set].join(" ");
      },
      contains: (token: string) => this.getClassTokens().includes(token),
      toggle: (token: string, force?: boolean) => {
        const has = this.classList.contains(token);
        const next = force !== undefined ? force : !has;
        if (next) this.classList.add(token);
        else this.classList.remove(token);
        return next;
      },
    };
  }

  private getClassTokens(): string[] {
    const raw = this.attrs.get("class") ?? "";
    return raw.trim() ? raw.trim().split(/\s+/) : [];
  }

  get className(): string {
    return this.attrs.get("class") ?? "";
  }

  set className(value: string) {
    const str = String(value);
    if (str.length === 0) {
      this.attrs.delete("class");
    } else {
      this.attrs.set("class", str);
    }
  }

  get id(): string {
    return this.attrs.get("id") ?? "";
  }

  set id(value: string) {
    const str = String(value);
    if (str.length === 0) {
      this.attrs.delete("id");
    } else {
      this.attrs.set("id", str);
    }
  }

  get title(): string {
    return this.attrs.get("title") ?? "";
  }

  set title(value: string) {
    const str = String(value);
    if (str.length === 0) {
      this.attrs.delete("title");
    } else {
      this.attrs.set("title", str);
    }
  }

  get name(): string {
    return this.attrs.get("name") ?? "";
  }

  set name(value: string) {
    const str = String(value);
    if (str.length === 0) {
      this.attrs.delete("name");
    } else {
      this.attrs.set("name", str);
    }
  }

  get type(): string {
    return this.attrs.get("type") ?? "";
  }

  set type(value: string) {
    const str = String(value);
    if (str.length === 0) {
      this.attrs.delete("type");
    } else {
      this.attrs.set("type", str);
    }
  }

  get htmlFor(): string {
    return this.attrs.get("for") ?? "";
  }

  set htmlFor(value: string) {
    const str = String(value);
    if (str.length === 0) {
      this.attrs.delete("for");
    } else {
      this.attrs.set("for", str);
    }
  }

  get hidden(): boolean {
    return this.attrs.has("hidden");
  }

  set hidden(value: boolean) {
    if (value) {
      this.attrs.set("hidden", "");
    } else {
      this.attrs.delete("hidden");
    }
  }

  get disabled(): boolean {
    return this.attrs.has("disabled");
  }

  set disabled(value: boolean) {
    if (value) {
      this.attrs.set("disabled", "");
    } else {
      this.attrs.delete("disabled");
    }
  }

  get open(): boolean {
    return this.attrs.has("open");
  }

  set open(value: boolean) {
    if (value) {
      this.attrs.set("open", "");
    } else {
      this.attrs.delete("open");
    }
  }

  get tabIndex(): number {
    const raw = this.attrs.get("tabindex");
    if (raw === undefined) return -1;
    const parsed = Number.parseInt(raw, 10);
    return Number.isNaN(parsed) ? -1 : parsed;
  }

  set tabIndex(value: number) {
    this.attrs.set("tabindex", String(Math.trunc(value)));
  }

  setAttribute(name: string, value: string): void {
    this.attrs.set(name, String(value));
  }

  getAttribute(name: string): string | null {
    return this.attrs.get(name) ?? null;
  }

  getAttributeNames(): string[] {
    return [...this.attrs.keys()];
  }

  removeAttribute(name: string): void {
    this.attrs.delete(name);
  }

  hasAttribute(name: string): boolean {
    return this.attrs.has(name);
  }

  getBoundingClientRect(): FakeRect {
    return { ...this.rect };
  }

  closest(selector: string): FakeElement | null {
    let cur: FakeNode | null = this;
    while (cur) {
      if (cur instanceof FakeElement && matchesSelectorList(cur, selector)) {
        return cur;
      }
      cur = cur.parentNode;
    }
    return null;
  }

  focus(): void {
    if (this.disabled || this.hidden) return;
    if (this.ownerDocument) {
      this.ownerDocument.activeElement = this;
    }
    this.dispatchEvent(new FakeEvent("focus", { bubbles: false }));
    this.dispatchEvent(new FakeEvent("focusin", { bubbles: true }));
  }

  blur(relatedTarget: FakeNode | null = null): void {
    if (this.ownerDocument && this.ownerDocument.activeElement === this) {
      this.ownerDocument.activeElement = null;
    }
    this.dispatchEvent(new FakeEvent("blur", { bubbles: false, relatedTarget }));
    this.dispatchEvent(new FakeEvent("focusout", { bubbles: true, relatedTarget }));
  }

  matches(selector: string): boolean {
    return matchesSelectorList(this, selector);
  }

  select(): void {
    // No-op for offscreen textarea copy path
  }

  click(): void {
    if (this.disabled) return;
    const ev = new FakeEvent("click", { bubbles: true });
    this.dispatchEvent(ev);
    if (
      !ev.defaultPrevented &&
      "popover" in FakeElement.prototype &&
      this.hasAttribute("popovertarget")
    ) {
      const targetId = this.getAttribute("popovertarget");
      const target = targetId ? this.ownerDocument?.getElementById(targetId) : null;
      if (target) {
        const action = (this.getAttribute("popovertargetaction") ?? "toggle").toLowerCase();
        const targetAny = target as unknown as {
          showPopover?: () => void;
          hidePopover?: () => void;
          togglePopover?: () => boolean;
        };
        if (action === "show") {
          targetAny.showPopover?.();
        } else if (action === "hide") {
          targetAny.hidePopover?.();
        } else {
          targetAny.togglePopover?.();
        }
      }
    }
  }
}

export class FakeDocument extends FakeNode {
  documentElement: FakeElement;
  body: FakeElement;
  activeElement: FakeElement | null;
  hidden: boolean;
  execCommandResult: boolean;

  constructor() {
    super(null);
    this.ownerDocument = this;
    this.documentElement = new FakeElement("html", this);
    this.documentElement.parentNode = this;
    this.body = new FakeElement("body", this);
    this.documentElement.append(this.body);
    this.childNodes.push(this.documentElement);
    this.activeElement = null;
    this.hidden = false;
    this.execCommandResult = false;
  }

  createElement(tag: string): FakeElement {
    return new FakeElement(tag, this);
  }

  createElementNS(ns: string, tag: string): FakeElement {
    return new FakeElement(tag, this, ns);
  }

  createDocumentFragment(): FakeDocumentFragment {
    return new FakeDocumentFragment(this);
  }

  getElementById(id: string): FakeElement | null {
    return this.querySelector(`#${id}`);
  }

  execCommand(_commandId: string): boolean {
    return this.execCommandResult;
  }
}

interface PendingTimer {
  id: number;
  fn: () => void;
  delay: number;
}

export interface FakeDomEnv {
  document: FakeDocument;
  window: {
    setTimeout: (fn: () => void, delay?: number) => number;
    clearTimeout: (id: number) => void;
  };
  flushTimers: () => number;
  pendingTimerCount: () => number;
  mockClipboard: (writeText?: (text: string) => Promise<void>) => void;
  mockUserAgent: (userAgent: string) => void;
  enableNativePopover: () => void;
  teardown: () => void;
}

export function installFakeDom(): FakeDomEnv {
  const g = globalThis as Record<string, unknown>;
  const savedDescriptors = new Map<string, PropertyDescriptor | undefined>();
  const touchGlobal = (key: string, value: unknown): void => {
    if (!savedDescriptors.has(key)) {
      savedDescriptors.set(key, Object.getOwnPropertyDescriptor(globalThis, key));
    }
    Object.defineProperty(globalThis, key, {
      value,
      configurable: true,
      enumerable: true,
      writable: true,
    });
  };

  const doc = new FakeDocument();
  let nextTimerId = 1;
  const timers = new Map<number, PendingTimer>();

  const fakeWindow = {
    setTimeout: (fn: () => void, delay = 0): number => {
      const id = nextTimerId;
      nextTimerId += 1;
      timers.set(id, { id, fn, delay });
      return id;
    },
    clearTimeout: (id: number): void => {
      timers.delete(id);
    },
  };

  touchGlobal("Node", FakeNode);
  touchGlobal("Element", FakeElement);
  touchGlobal("HTMLElement", FakeElement);
  touchGlobal("SVGElement", FakeElement);
  touchGlobal("DocumentFragment", FakeDocumentFragment);
  touchGlobal("Event", FakeEvent);
  touchGlobal("document", doc);
  touchGlobal("window", fakeWindow);

  let currentUa = typeof navigator !== "undefined" ? navigator.userAgent : "Node.js/24";
  let currentClipboard: { writeText: (text: string) => Promise<void> } | undefined = undefined;

  const applyNavigator = (): void => {
    const navObj: Record<string, unknown> = { userAgent: currentUa };
    if (currentClipboard) {
      navObj.clipboard = currentClipboard;
    }
    touchGlobal("navigator", navObj);
  };

  let nativePopoverInstalled = false;
  const savedProtoDescriptors = new Map<string, PropertyDescriptor | undefined>();
  const popoverProtoKeys = ["popover", "showPopover", "hidePopover", "togglePopover"] as const;

  const enableNativePopover = (): void => {
    if (nativePopoverInstalled) return;
    nativePopoverInstalled = true;
    for (const key of popoverProtoKeys) {
      savedProtoDescriptors.set(
        key,
        Object.getOwnPropertyDescriptor(FakeElement.prototype, key),
      );
    }
    Object.defineProperty(FakeElement.prototype, "popover", {
      configurable: true,
      get(this: FakeElement): string | null {
        return this.getAttribute("popover");
      },
      set(this: FakeElement, value: string | null) {
        if (value === null) {
          this.removeAttribute("popover");
        } else {
          this.setAttribute("popover", String(value));
        }
      },
    });
    Object.defineProperty(FakeElement.prototype, "showPopover", {
      configurable: true,
      writable: true,
      value(this: FakeElement): void {
        if (this._popoverOpen) return;
        this._popoverOpen = true;
        this.dispatchEvent(
          new FakeEvent("toggle", {
            bubbles: false,
            oldState: "closed",
            newState: "open",
          }),
        );
      },
    });
    Object.defineProperty(FakeElement.prototype, "hidePopover", {
      configurable: true,
      writable: true,
      value(this: FakeElement): void {
        if (!this._popoverOpen) return;
        this._popoverOpen = false;
        this.dispatchEvent(
          new FakeEvent("toggle", {
            bubbles: false,
            oldState: "open",
            newState: "closed",
          }),
        );
      },
    });
    Object.defineProperty(FakeElement.prototype, "togglePopover", {
      configurable: true,
      writable: true,
      value(this: FakeElement, force?: boolean): boolean {
        const next = force !== undefined ? Boolean(force) : !this._popoverOpen;
        const self = this as unknown as { showPopover: () => void; hidePopover: () => void };
        if (next) {
          self.showPopover();
        } else {
          self.hidePopover();
        }
        return this._popoverOpen;
      },
    });
  };

  return {
    document: doc,
    window: fakeWindow,
    flushTimers: (): number => {
      const batch = [...timers.values()];
      timers.clear();
      for (const entry of batch) {
        entry.fn();
      }
      return batch.length;
    },
    pendingTimerCount: (): number => timers.size,
    mockClipboard: (writeText?: (text: string) => Promise<void>): void => {
      currentClipboard = writeText ? { writeText } : undefined;
      applyNavigator();
    },
    mockUserAgent: (userAgent: string): void => {
      currentUa = userAgent;
      applyNavigator();
    },
    enableNativePopover,
    teardown: (): void => {
      timers.clear();
      if (nativePopoverInstalled) {
        const proto = FakeElement.prototype as unknown as Record<string, unknown>;
        for (const [key, desc] of savedProtoDescriptors.entries()) {
          if (desc === undefined) {
            delete proto[key];
          } else {
            Object.defineProperty(FakeElement.prototype, key, desc);
          }
        }
        savedProtoDescriptors.clear();
        nativePopoverInstalled = false;
      }
      for (const [key, desc] of savedDescriptors.entries()) {
        if (desc === undefined) {
          delete g[key];
        } else {
          Object.defineProperty(globalThis, key, desc);
        }
      }
      savedDescriptors.clear();
    },
  };
}
