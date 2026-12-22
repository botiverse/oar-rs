// Kimi 2.10's startup login refresh: lock, a slow answer, then the save. `acp`
// waits only two seconds for it after EOF; `web` finishes it after /shutdown.
import { mkdirSync, rmdirSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { join } from "node:path";
import { createInterface } from "node:readline";

const home = process.env.KIMI_CODE_HOME;
const lock = join(home, "oauth", "kimi-code.lock");
const saved = new Promise(resolve => setTimeout(() => {
  mkdirSync(lock, { recursive: true });
  setTimeout(() => {
    writeFileSync(join(home, "credentials", "kimi-code.json"), JSON.stringify({
      access_token: "fresh", refresh_token: "rotated", expires_at: Date.now() / 1000 + 900, expires_in: 900,
    }));
    rmdirSync(lock);
    resolve();
  }, 3000);
}, Number(process.env.FAKE_KIMI_LOCK_AFTER_MS ?? 0)));

if (process.argv[2] === "acp") {
  const input = createInterface({ input: process.stdin });
  input.on("line", line => {
    const { id, method } = JSON.parse(line);
    const result = method === "initialize" ? { protocolVersion: 1, authMethods: [{ id: "login", name: "Login" }] } : {};
    process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id, result }) + "\n");
  });
  input.on("close", async () => {
    await Promise.race([saved, new Promise(resolve => setTimeout(resolve, 2000))]);
    process.exit(0);
  });
} else {
  const server = createServer((req, res) => {
    const path = req.url.slice("/api/v1".length);
    const data = path === "/workspaces" ? (req.method === "POST" ? { id: "one" } : { items: [] })
      : path.endsWith("/skills") ? { skills: [] } : {};
    req.resume();
    res.end(JSON.stringify({ code: 0, data }));
    if (path === "/shutdown") saved.then(() => process.exit(0));
  });
  server.listen(0, "127.0.0.1", () => console.log(`http://127.0.0.1:${server.address().port}/#token=synthetic`));
}
