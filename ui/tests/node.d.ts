declare module "node:assert/strict" {
  interface AssertStrict {
    (value: unknown, message?: string | Error): asserts value;
    ok(value: unknown, message?: string | Error): asserts value;
    equal(actual: unknown, expected: unknown, message?: string | Error): void;
    strictEqual(actual: unknown, expected: unknown, message?: string | Error): void;
    notEqual(actual: unknown, expected: unknown, message?: string | Error): void;
    deepEqual(actual: unknown, expected: unknown, message?: string | Error): void;
    match(value: string, regExp: RegExp, message?: string | Error): void;
    doesNotMatch(value: string, regExp: RegExp, message?: string | Error): void;
    doesNotThrow(fn: () => unknown, message?: string | Error): void;
    throws(fn: () => unknown, error?: unknown, message?: string | Error): void;
    rejects(
      block: (() => Promise<unknown>) | Promise<unknown>,
      error?: unknown,
      message?: string | Error,
    ): Promise<void>;
    fail(message?: string | Error): never;
  }

  const assert: AssertStrict;
  export default assert;
  export const ok: AssertStrict["ok"];
  export const equal: AssertStrict["equal"];
  export const strictEqual: AssertStrict["strictEqual"];
  export const notEqual: AssertStrict["notEqual"];
  export const deepEqual: AssertStrict["deepEqual"];
  export const match: AssertStrict["match"];
  export const doesNotMatch: AssertStrict["doesNotMatch"];
  export const doesNotThrow: AssertStrict["doesNotThrow"];
  export const throws: AssertStrict["throws"];
  export const rejects: AssertStrict["rejects"];
  export const fail: AssertStrict["fail"];
}

declare module "node:test" {
  export interface MockTracker {
    method<T extends object, K extends keyof T>(
      object: T,
      methodName: K,
      implementation?: (...args: never[]) => unknown,
    ): void;
  }

  export interface TestContext {
    readonly name: string;
    readonly mock: MockTracker;
    after(fn?: () => unknown): void;
  }

  export type TestFn = (t: TestContext) => void | Promise<void>;
  export type SuiteFn = () => void | Promise<void>;

  export function test(name: string, fn: TestFn): void;
  export function describe(name: string, fn: SuiteFn): void;
  export function it(name: string, fn: TestFn): void;
  export function beforeEach(fn: TestFn): void;
  export function afterEach(fn: TestFn): void;
}

declare module "node:fs" {
  export interface Dirent {
    readonly name: string;
    isDirectory(): boolean;
    isFile(): boolean;
  }

  export function readFileSync(path: string | URL, encoding: "utf8" | { encoding: "utf8" }): string;
  export function existsSync(path: string | URL): boolean;
  export function readdirSync(path: string | URL, options: { withFileTypes: true }): Dirent[];
  export function readdirSync(path: string | URL): string[];

  const fs: {
    readFileSync: typeof readFileSync;
    existsSync: typeof existsSync;
    readdirSync: typeof readdirSync;
  };
  export default fs;
}

declare module "node:path" {
  export function join(...paths: string[]): string;
  export function resolve(...paths: string[]): string;
  export function dirname(p: string): string;
  export function basename(p: string, suffix?: string): string;

  const path: {
    join: typeof join;
    resolve: typeof resolve;
    dirname: typeof dirname;
    basename: typeof basename;
  };
  export default path;
}

declare module "node:url" {
  export function fileURLToPath(url: string | URL): string;
}

declare module "node:timers/promises" {
  export function setImmediate<T = void>(value?: T): Promise<T>;
}
