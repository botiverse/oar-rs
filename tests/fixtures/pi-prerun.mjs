// Pi 1.9's RPC order for a prompt that needs a compaction first: the prompt is
// answered after compaction_end, and an abort meanwhile ends the run at once.
import { createInterface } from "node:readline";

if (process.argv.includes("--version")) {
  console.log("1.9.0");
  process.exit(0);
}
const emit = message => process.stdout.write(JSON.stringify(message) + "\n");
const reply = ({ id, type }, data) => emit({ type: "response", id, command: type, success: true, data });
let finish;
createInterface({ input: process.stdin }).on("line", async line => {
  const command = JSON.parse(line);
  if (command.type === "get_state") {
    reply(command, { sessionId: "pi-prerun", model: { provider: "p", id: "m" }, thinkingLevel: "off" });
  } else if (command.type === "abort") {
    finish?.(true);
    reply(command);
  } else if (command.type === "prompt") {
    if (command.message === "refuse") {
      emit({ type: "response", id: command.id, command: "prompt", success: false, error: "no model" });
      return;
    }
    // Leave time for an abort sent before the compaction starts.
    await new Promise(resolve => setTimeout(resolve, 200));
    emit({ type: "compaction_start", reason: "threshold" });
    const aborted = await new Promise(resolve => {
      finish = resolve;
      setTimeout(resolve, Number(process.env.FAKE_PI_COMPACTION_MS), false);
    });
    finish = undefined;
    emit({ type: "compaction_end", reason: "threshold", aborted, willRetry: false });
    reply(command, { disposition: "started" });
    emit({ type: "agent_start" });
    emit({ type: "agent_end", messages: [] });
    emit({ type: "agent_settled", aborted });
  } else reply(command, {});
}).on("close", () => process.exit(0));
