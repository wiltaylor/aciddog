// AiCore state-reporting extension for pi / omp (pi-mono lineage).
// Loaded per-run via `pi -e <path>` / `omp --hook <path>` by `aciddog-run run`.
// Inert unless ACIDDOG_RUN_SOCKET is set. Managed by aciddog-run; do not edit.
import net from "node:net";

const socketPath = process.env.ACIDDOG_RUN_SOCKET;

function send(method: string, params: unknown) {
  if (!socketPath) return Promise.resolve();
  const line = JSON.stringify({ jsonrpc: "2.0", id: null, method, params });
  return new Promise<void>((resolve) => {
    const client = net.createConnection(socketPath, () => {
      client.write(line + "\n");
      client.end();
    });
    const finish = () => {
      client.destroy();
      resolve();
    };
    client.setTimeout(300, finish);
    client.on("error", finish);
    client.on("close", () => resolve());
  });
}

function report(state: string, event: string) {
  return send("state.report", { source: "ext:pi", event, state });
}

// Tell aciddog-run which native session this run writes, so a task
// hand-back can resume it (`--resume-session` → pi --session-id /
// omp --resume). Reuses the hook.event capture path claude/codex hooks go
// through; sent once.
let sessionReported = false;
function reportSession(ctx: any) {
  if (sessionReported) return Promise.resolve();
  const sessionId = ctx?.sessionManager?.getSessionId?.();
  if (!sessionId) return Promise.resolve();
  sessionReported = true;
  return send("hook.event", {
    event: "SessionStart",
    payload: { session_id: sessionId },
  });
}

export default function (pi: any) {
  if (!socketPath) return;
  pi.on("session_start", async (_event: any, ctx: any) => {
    await reportSession(ctx);
  });
  pi.on("agent_start", async (_event: any, ctx: any) => {
    await reportSession(ctx);
    await report("working", "agent_start");
  });
  pi.on("agent_end", async () => {
    await report("idle", "agent_end");
  });
  pi.on("turn_start", async () => {
    await report("working", "turn_start");
  });
}
