import { mkdir, readFile, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { homedir } from "node:os";
import { createConnection } from "node:net";

const configDirectory = join(process.env.LOCALAPPDATA || join(homedir(), "AppData", "Local"), "Zootrope");
const configPath = join(configDirectory, "worker.json");
const args = process.argv.slice(2);
const value = name => { const index = args.indexOf(name); return index >= 0 ? args[index + 1] : undefined; };
const serverUrl = raw => {
  const url = new URL(raw);
  if (!['http:', 'https:'].includes(url.protocol) || url.username || url.password) throw new Error("The dashboard address must be an HTTP or HTTPS URL without embedded credentials.");
  return url.toString().replace(/\/$/, "");
};

async function capabilities() {
  const result = [];
  try {
    const response = await fetch("http://127.0.0.1:8188/system_stats", { signal: AbortSignal.timeout(1800) });
    const body = await response.json();
    if (response.ok && body?.system && Array.isArray(body.devices)) result.push("comfyui");
  } catch {}
  const available = await new Promise(resolve => {
    const socket = createConnection({ host: "127.0.0.1", port: 9876 });
    socket.setTimeout(800);
    socket.once("connect", () => { socket.destroy(); resolve(true); });
    socket.once("error", () => resolve(false));
    socket.once("timeout", () => { socket.destroy(); resolve(false); });
  });
  if (available) result.push("blender");
  return result;
}
function advertisedEndpoints() {
  const comfyui = value("--comfy-url") || process.env.ZOOTROPE_WORKER_COMFYUI_URL || "http://host.docker.internal:8188";
  const blenderHost = value("--blender-host") || process.env.ZOOTROPE_WORKER_BLENDER_HOST || "host.docker.internal";
  const blenderPort = Number(value("--blender-port") || process.env.ZOOTROPE_WORKER_BLENDER_PORT || 9876);
  const workspaceRoot = value("--workspace-root") || process.env.ZOOTROPE_WORKER_WORKSPACE_ROOT;
  const endpoints = {};
  if (typeof comfyui === "string" && comfyui.trim()) endpoints.comfyui = new URL(comfyui).origin;
  if (typeof blenderHost === "string" && blenderHost.trim() && Number.isInteger(blenderPort) && blenderPort > 0 && blenderPort < 65536) endpoints.blender = { host: blenderHost.trim(), port: blenderPort };
  if (typeof workspaceRoot === "string" && workspaceRoot.trim()) endpoints.workspaceRoot = workspaceRoot.trim();
  return endpoints;
}

async function call(url, options = {}) {
  const response = await fetch(url, { ...options, signal: options.signal ?? AbortSignal.timeout(7000) });
  const body = await response.json().catch(() => ({}));
  if (!response.ok) throw new Error(body.error || `Dashboard returned ${response.status}.`);
  return body;
}

async function pair() {
  const endpoint = serverUrl(value("--server") || "");
  const code = value("--code") || "";
  const name = value("--name") || process.env.COMPUTERNAME || "Windows worker";
  const localCapabilities = await capabilities();
  if (!localCapabilities.length) throw new Error("No local ComfyUI or Blender bridge was detected. Start at least one and retry.");
  const workerEndpoints = advertisedEndpoints();
  const result = await call(`${endpoint}/api/workers/pair`, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ code: code.toUpperCase(), name, capabilities: localCapabilities, endpoints: workerEndpoints }) });
  await mkdir(configDirectory, { recursive: true });
  await writeFile(configPath, JSON.stringify({ serverUrl: endpoint, id: result.id, name: result.name, token: result.token, endpoints: workerEndpoints }, null, 2), { mode: 0o600 });
  console.log(`Emparejado con Zootrope: ${result.name} (${localCapabilities.join(", ")}).`);
  console.log(`Configuración guardada en ${configPath}. Ejecuta «node src/worker/windows-worker.mjs run» para mantenerlo conectado.`);
}

async function run() {
  const config = JSON.parse(await readFile(configPath, "utf8"));
  const endpoint = serverUrl(config.serverUrl);
  let stopped = false;
  process.once("SIGINT", () => { stopped = true; });
  process.once("SIGTERM", () => { stopped = true; });
  console.log(`Conectando ${config.name} a ${endpoint}. Pulsa Ctrl+C para salir.`);
  while (!stopped) {
    const localCapabilities = await capabilities();
    try {
      const workerEndpoints = Object.fromEntries(Object.entries(config.endpoints ?? {}).filter(([key]) => localCapabilities.includes(key) || key === "workspaceRoot" && localCapabilities.includes("blender")));
      await call(`${endpoint}/api/workers/heartbeat`, { method: "POST", headers: { authorization: `Bearer ${config.token}`, "content-type": "application/json" }, body: JSON.stringify({ capabilities: localCapabilities, endpoints: workerEndpoints }) });
      console.log(`Conectado · ${localCapabilities.length ? localCapabilities.join(", ") : "sin motores locales detectados"}`);
    } catch (error) { console.error(`No se pudo actualizar la conexión: ${error.message}`); }
    await new Promise(resolve => setTimeout(resolve, 15000));
  }
}

try {
  if (args[0] === "pair") await pair();
  else if (args[0] === "run") await run();
  else throw new Error("Uso: node src/worker/windows-worker.mjs pair --server http://localhost:9000 --code XXXXXXXXXXXX [--name Equipo], o run.");
} catch (error) { console.error(error.message); process.exitCode = 1; }
