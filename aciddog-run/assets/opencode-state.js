// AiCore state-reporting plugin for opencode.
// Installed by `aciddog-run integrate opencode`; managed by aciddog-run — reinstalling
// or updating the integration overwrites this file. Inert unless
// ACIDDOG_RUN_SOCKET is set (i.e. opencode was launched by `aciddog-run run`).
// ACIDDOG_RUN_INTEGRATION_ID=opencode
// ACIDDOG_RUN_INTEGRATION_VERSION=1
import net from "node:net";

const socketPath = process.env.ACIDDOG_RUN_SOCKET;

function report(state, event) {
  if (!socketPath) return Promise.resolve();
  const line = JSON.stringify({
    jsonrpc: "2.0",
    id: null,
    method: "state.report",
    params: { source: "plugin:opencode", event, state },
  });
  return new Promise((resolve) => {
    const client = net.createConnection(socketPath, () => {
      client.write(`${line}\n`);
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

export const AiCoreAgentStatePlugin = async () => {
  if (!socketPath) {
    return {};
  }

  return {
    event: async ({ event }) => {
      const type = event?.type;
      const properties = event?.properties ?? {};

      switch (type) {
        case "permission.asked":
        case "question.asked":
          await report("blocked", type);
          break;
        case "permission.replied": {
          const reply = properties.reply ?? properties.response;
          if (reply === "reject") {
            await report("idle", type);
          } else if (reply === "once" || reply === "always") {
            await report("working", type);
          }
          break;
        }
        case "question.replied":
          await report("working", type);
          break;
        case "question.rejected":
          await report("idle", type);
          break;
        case "session.status": {
          const status =
            typeof properties.status === "string"
              ? properties.status
              : properties.status?.type;
          if (status === "busy" || status === "retry") {
            await report("working", type);
          } else if (status === "idle") {
            await report("idle", type);
          }
          break;
        }
        case "session.idle":
          await report("idle", type);
          break;
        default:
          break;
      }
    },
  };
};
