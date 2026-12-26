import assert from "node:assert/strict";
import test from "node:test";
import { readFileSync } from "node:fs";
import vm from "node:vm";

const root = new URL("../", import.meta.url);

function stripTypescript(source) {
    const a = source.indexOf("type SessionRequest");
    const b = source.indexOf("const IDLE_TIMEOUT_MS");
    let out = source.slice(0, a) + source.slice(b);
    const pairs = [
        ["export async function ", "async function "],
        ["export function ", "function "],
        ["release!: () => void", "release"],
        [": Promise<void>[]", ""],
        [": Promise<void>", ""],
        ["new Promise<void>", "new Promise"],
        ["<string, ManagedSession>", ""],
        ["<string, number>", ""],
        [": SessionRequest", ""],
        [": ManagedSession", ""],
        [": string", ""],
        [": number", ""],
        [": boolean", ""],
        ["request.sessionId)!", "request.sessionId)"],
    ];
    for (const [from, to] of pairs) out = out.split(from).join(to);
    return out;
}

function loadSessions(closeImpl) {
    const source = stripTypescript(readFileSync(new URL("src/sessions.ts", root), "utf8"));
    const calls = [];
    const logs = [];
    const context = vm.createContext({
        console: { log: (...args) => logs.push(args.join(" ")), error: (...args) => logs.push(args.join(" ")) },
        Date, Map, Promise,
        ToolPkg: { ipc: { call: async () => {} } },
        Tools: { System: { terminal: {
            screen: async () => ({ commandRunning: false }),
            closeIfIdle: closeImpl || (async (sessionId, sessionName) => {
                calls.push({ sessionId, sessionName });
                const actual = sessionId === "s-gen2" ? "chat_generation_2" : "chat";
                const suffix = sessionName + "_generation_";
                const ok = actual === sessionName || (actual.startsWith(suffix) && /^[0-9]+$/.test(actual.slice(suffix.length)));
                if (!ok) throw new Error("Error closing terminal session: Terminal session name does not match");
                return { success: true, message: "closed" };
            }),
        } } },
    });
    const code = source + "\n;globalThis.__api = { receiveSessionRequest, sweepIdleSessions, __peek: (id) => sessions.get(id) };";
    vm.runInContext(code, context, { filename: "sessions.ts" });
    return { ...context.__api, calls, logs };
}

test("idle sweep passes the real session name so closeSessionIfIdle accepts it", async () => {
    const api = loadSessions();
    await api.receiveSessionRequest({ action: "track", sessionId: "s-gen2", sessionName: "chat", family: "chat_profile_p1" });
    await api.receiveSessionRequest({ action: "release_session", sessionId: "s-gen2" });
    api.__peek("s-gen2").lastUsed = Date.now() - 11 * 60 * 1000;
    await api.sweepIdleSessions();
    await new Promise((resolve) => setTimeout(resolve, 10));
    assert.equal(api.calls.length, 1, `expected one closeIfIdle call, logs=${api.logs.join(";")}`);
    assert.equal(api.calls[0].sessionName, "chat");
    assert.equal(api.__peek("s-gen2"), undefined, "closed idle session must be removed from map");
});

test("family lease still protects a session from idle sweep", async () => {
    const api = loadSessions();
    await api.receiveSessionRequest({ action: "track", sessionId: "s-gen2", sessionName: "chat", family: "chat_profile_p1" });
    await api.receiveSessionRequest({ action: "release_session", sessionId: "s-gen2" });
    api.__peek("s-gen2").lastUsed = Date.now() - 11 * 60 * 1000;
    await api.receiveSessionRequest({ action: "acquire_family", sessionName: "chat_profile_p1" });
    await api.sweepIdleSessions();
    await new Promise((resolve) => setTimeout(resolve, 10));
    assert.equal(api.calls.length, 0, "active family lease must block idle close");
    await api.receiveSessionRequest({ action: "release_family", sessionName: "chat_profile_p1" });
});

test("tools.ts track sites pass real sessionName and family values from scope", async () => {
    const tools = readFileSync(new URL("src/tools.ts", root), "utf8");
    // Verify both destructure sites define sessionName and sessionFamily before track calls.
    const matches = [...tools.matchAll(/const \{ profileId, sessionName, sessionFamily \} = await selectProfile\([^)]*\);/g)];
    assert.equal(matches.length, 2, "both terminal() and terminal_open() destructure sessionName");
    // Execute the track statement with real in-scope identifiers in a JS sandbox.
    const stmt = tools.match(/await manageSessions\(\{ action: "track", sessionId: event\.sessionId[^;]+;/)[0];
    const recorded = [];
    const AsyncFn = Object.getPrototypeOf(async function(){}).constructor;
    const fn = new AsyncFn("manageSessions", "event", "sessionName", "sessionFamily", "return " + stmt.slice(0, stmt.length - 1));
    await fn(async (r) => recorded.push(r), { sessionId: "ev-1" }, "super_admin_default_session_p1_c1", "super_admin_default_session_p1_c1_profile_p1");
    assert.equal(recorded[0].sessionName, "super_admin_default_session_p1_c1");
    assert.equal(recorded[0].family, "super_admin_default_session_p1_c1_profile_p1");
    const openStmt = tools.match(/await manageSessions\(\{ action: "track", sessionId: session\.sessionId[^;]+;/)[0];
    const fn2 = new AsyncFn("manageSessions", "session", "sessionName", "sessionFamily", "return " + openStmt.slice(0, openStmt.length - 1));
    await fn2(async (r) => recorded.push(r), { sessionId: "open-1" }, "base", "base_profile_p1");
    assert.equal(recorded[1].sessionName, "base");
    assert.equal(recorded[1].family, "base_profile_p1");
});

test("tools.ts close() forgets missing sessions but propagates real I/O failures", async () => {
    const raw = readFileSync(new URL("src/tools.ts", root), "utf8");
    const start = raw.indexOf("async function close(params: TerminalSessionParams) {");
    assert.ok(start >= 0, "close function found");
    const nextDoc = raw.indexOf("/**", start);
    const fnSource = raw.slice(start, nextDoc)
        .replace(": TerminalSessionParams", "")
        .replace(": { success: boolean; message: string; sessionId?: string }", "");
    const calls = [];
    let behavior = async () => ({ success: true, message: "ok" });
    const context = vm.createContext({
        manageSessions: async (req) => { calls.push(req); },
        Tools: { System: { terminal: { close: (...args) => behavior(...args) } } },
    });
    vm.runInContext(fnSource + "\n;globalThis.__close = close;", context);

    behavior = async () => { throw new Error("Shizuku terminal session does not exist"); };
    const missingResult = await context.__close({ sessionId: "gone" });
    assert.equal(missingResult.success, true);
    assert.ok(calls.some((c) => c.action === "forget" && c.sessionId === "gone"), "missing session must be forgotten");

    calls.length = 0;
    behavior = async () => { throw new Error("I/O failure writing to PTY"); };
    await assert.rejects(() => context.__close({ sessionId: "io-fail" }), /I\/O failure/);
    assert.ok(!calls.some((c) => c.action === "forget"), "real close failure must NOT forget session");
    calls.length = 0;
    behavior = async () => { throw new Error("close failed: PTY stream already closed"); };
    await assert.rejects(() => context.__close({ sessionId: "pty-closed" }));
    assert.ok(!calls.some((c) => c.action === "forget"), "non-handle already-closed error must NOT forget session");
    for (const msg of ["PTY session does not exist: x", "wrap failed after: Terminal session does not exist: y", "prefix Terminal session is not registered: z"]) {
        calls.length = 0;
        behavior = async () => { throw new Error(msg); };
        await assert.rejects(() => context.__close({ sessionId: "neg" }));
        assert.ok(!calls.some((c) => c.action === "forget"), `must NOT forget on: ${msg}`);
    }
    calls.length = 0;
    behavior = async () => { throw new Error("Android PTY session does not exist: h1"); };
    const androidMissing = await context.__close({ sessionId: "h1" });
    assert.equal(androidMissing.success, true);
    assert.ok(calls.some((c) => c.action === "forget"));
});

test("acquire_family waits for an in-flight idle close of the same family", async () => {
    let releaseClose;
    const closeGate = new Promise((resolve) => { releaseClose = resolve; });
    let closeStarted;
    const startedSignal = new Promise((resolve) => { closeStarted = resolve; });
    const api = loadSessions(async (sessionId, sessionName) => {
        closeStarted();
        await closeGate;
        return { success: true, message: "closed" };
    });
    await api.receiveSessionRequest({ action: "track", sessionId: "s-race", sessionName: "chat", family: "fam-1" });
    await api.receiveSessionRequest({ action: "release_session", sessionId: "s-race" });
    api.__peek("s-race").lastUsed = Date.now() - 11 * 60 * 1000;
    const sweep = api.sweepIdleSessions();
    await startedSignal;
    let familyAcquired = false;
    const acq = api.receiveSessionRequest({ action: "acquire_family", sessionName: "fam-1" }).then(() => { familyAcquired = true; });
    await new Promise((r) => setTimeout(r, 20));
    assert.equal(familyAcquired, false, "acquire_family must block until in-flight close resolves");
    releaseClose();
    await Promise.all([sweep, acq]);
    assert.equal(familyAcquired, true);
});
