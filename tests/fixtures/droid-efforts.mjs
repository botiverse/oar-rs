// A droid 1.28.0 or later: it reports the reasoning effort it was asked for as
// applied, even one its model does not list. Its open answer lists the levels.
import { appendFileSync } from "node:fs";
import { createInterface } from "node:readline";

const write = (value) => { process.stdout.write(`${JSON.stringify({ jsonrpc: "2.0", factoryApiVersion: "1.0.0", ...value })}\n`); };
const sessionId = "11111111-1111-4111-8111-111111111111";
const settings = { modelId: "narrow", reasoningEffort: "low", autonomyLevel: "medium" };
const availableModels = [
  { id: "narrow", supportedReasoningEfforts: ["low", "high"] },
  { id: "wide", supportedReasoningEfforts: ["low", "high", "xhigh"] },
];

const input = createInterface({ input: process.stdin });
input.on("close", () => { process.exit(0); });
input.on("line", (line) => {
  const { id, method, params } = JSON.parse(line);
  if (process.env.DROID_METHODS) { appendFileSync(process.env.DROID_METHODS, `${method}\n`); }
  const reply = (result) => { write({ type: "response", id, result }); };
  const update = () => {
    if (params.modelId) { settings.modelId = params.modelId; }
    if (params.reasoningEffort) { settings.reasoningEffort = params.reasoningEffort; }
  };
  switch (method) {
    case "droid.initialize_session":
      update();
      reply({ sessionId, session: { messages: [] }, settings, availableModels });
      return;
    case "droid.load_session":
      // A saved session opens with its saved settings.
      reply({ sessionId, session: { messages: [] }, settings, availableModels, cwd: process.cwd() });
      return;
    case "droid.update_session_settings":
      update();
      reply({});
      write({ type: "notification", method: "droid.session_notification", params: { sessionId, notification: { type: "settings_updated", settings } } });
      return;
    default:
      reply({});
  }
});
