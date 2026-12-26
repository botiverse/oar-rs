// Claude's startup login refresh: the lock, a slow answer, then the save. After
// stdin EOF Claude waits only a short time for it.
import { mkdirSync, rmdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { createInterface } from "node:readline";

if (process.argv.includes("--help")) {
  console.log("--safe-mode");
  process.exit(0);
}
const home = process.env.CLAUDE_CONFIG_DIR;
const lock = join(home, ".oauth_refresh.lock");
setTimeout(() => {
  mkdirSync(lock);
  setTimeout(() => {
    writeFileSync(join(home, ".credentials.json"), JSON.stringify({
      claudeAiOauth: { refreshToken: "rotated", expiresAt: Date.now() + 3_600_000 },
    }));
    rmdirSync(lock);
  }, 1500);
}, 400);
const input = createInterface({ input: process.stdin });
input.on("line", line => {
  const { request_id, request } = JSON.parse(line);
  const response = {
    initialize: { commands: [], account: {} },
    list_models: { models: [] },
    get_context_usage: { skills: { totalSkills: 0, includedSkills: 0, skillFrontmatter: [] } },
    get_usage: { rate_limits_available: false },
  }[request.subtype];
  if (process.env.FAKE_CLAUDE_SILENT) return;
  console.log(JSON.stringify({ type: "control_response", response: { subtype: "success", request_id, response } }));
});
input.on("close", () => setTimeout(() => process.exit(0), 200));
