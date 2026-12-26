// Kimi 2.10 without its login lock (Windows, KIMI_DISABLE_OAUTH_LOCK=1): each
// process renews a due login at startup. Each request is logged in `requests`.
import { appendFileSync, readFileSync, renameSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { join } from "node:path";
import { createInterface } from "node:readline";

const home = process.env.KIMI_CODE_HOME;
const file = join(home, "credentials", "kimi-code.json");
const { refresh_token, expires_at } = JSON.parse(readFileSync(file, "utf8"));
const saved = expires_at > Date.now() / 1000 ? Promise.resolve() : new Promise(resolve => {
  appendFileSync(join(home, "requests"), refresh_token + "\n");
  setTimeout(() => {
    const next = `${file}.${process.pid}`;
    writeFileSync(next, JSON.stringify({
      access_token: "fresh", refresh_token: "rotated", expires_at: Date.now() / 1000 + 900, expires_in: 900,
    }));
    renameSync(next, file);
    resolve();
  }, 300);
});

if (process.argv[2] === "provider") {
  await saved;
  console.log(JSON.stringify({ providers: {} }));
} else if (process.argv[2] === "acp") {
  const input = createInterface({ input: process.stdin });
  input.on("line", line => {
    const { id, method } = JSON.parse(line);
    const result = method === "initialize" ? { protocolVersion: 1, authMethods: [{ id: "login", name: "Login" }] }
      : method === "session/new" ? { sessionId: "one", configOptions: [{ id: "model", category: "model", currentValue: "k3", options: [{ value: "k3" }] }] } : {};
    process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id, result }) + "\n");
  });
  input.on("close", () => saved.then(() => process.exit(0)));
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
