// An extension starts the compaction, so no command of the client is pending.
// "manual" is ctx.compact() while idle. "threshold" is a run of the extension
// that needs a compaction first. Pi 1.12 refuses prompts during both.
import { existsSync } from "node:fs";
import { createInterface } from "node:readline";

if (process.argv.includes("--version")) {
  console.log("1.12.0");
  process.exit(0);
}
const emit = message => process.stdout.write(JSON.stringify(message) + "\n");
const reply = ({ id, type }, data) => emit({ type: "response", id, command: type, success: true, data });
const run = () => {
  emit({ type: "agent_start" });
  emit({ type: "agent_end", messages: [] });
  emit({ type: "agent_settled", aborted: false });
};
let busy = false;
let aborted = false;
async function compact(reason) {
  busy = true;
  emit({ type: "compaction_start", reason });
  while (!aborted && !existsSync("release")) await new Promise(resolve => setTimeout(resolve, 10));
  if (reason === "manual") busy = false;
  emit({ type: "compaction_end", reason, aborted, willRetry: false });
  if (reason === "threshold") {
    // The run still has to start when the compaction ends.
    await new Promise(resolve => setTimeout(resolve, 100));
    busy = false;
    run();
  }
}
createInterface({ input: process.stdin }).on("line", line => {
  const command = JSON.parse(line);
  if (command.type === "get_state") {
    reply(command, { sessionId: "pi-extension", model: { provider: "p", id: "m" }, thinkingLevel: "off" });
  } else if (command.type === "abort") {
    aborted = true;
    reply(command);
  } else if (command.type === "prompt" && command.message.startsWith("/")) {
    reply(command, { disposition: "handled" });
    compact(command.message.slice(1));
  } else if (command.type === "prompt" && busy) {
    emit({ type: "response", id: command.id, command: "prompt", success: false, error: "Pi is not ready for a prompt" });
  } else if (command.type === "prompt") {
    reply(command, { disposition: "started" });
    run();
  } else reply(command, {});
}).on("close", () => process.exit(0));
