// AiCore state-reporting extension for pi / omp (pi-mono lineage).
// Loaded per-run via `pi -e <path>` / `omp --hook <path>` by `aciddog-run run`.
// Inert unless ACIDDOG_RUN_SOCKET is set. Managed by aciddog-run; do not edit.
import net from "node:net";

const socketPath = process.env.ACIDDOG_RUN_SOCKET;

function report(state: string, event: string) {
  if (!socketPath) return Promise.resolve();
  const line = JSON.stringify({
    jsonrpc: "2.0",
    id: null,
    method: "state.report",
    params: { source: "ext:pi", event, state },
  });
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

export default function (pi: any) {
  if (!socketPath) return;
  pi.on("agent_start", async () => {
    await report("working", "agent_start");
  });
  pi.on("agent_end", async () => {
    await report("idle", "agent_end");
  });
  pi.on("turn_start", async () => {
    await report("working", "turn_start");
  });
}
