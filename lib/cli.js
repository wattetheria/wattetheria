const crypto = require("node:crypto");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { spawnSync } = require("node:child_process");
const { createInterface } = require("node:readline/promises");
const readline = require("node:readline");
const native = require("./native");
const nativeRelease = require("./native-release");
const publicMcp = require("./mcp-public");

const PACKAGE_ROOT = path.resolve(__dirname, "..");
const PACKAGE_JSON = require(path.join(PACKAGE_ROOT, "package.json"));
const WATTETHERIA_HOME_DIR = path.join(os.homedir(), ".wattetheria");
const DEFAULT_DEPLOY_DIR = path.join(os.homedir(), ".wattetheria", "deploy");
const DEFAULT_PROJECT_NAME = "wattetheria";
const POSTGRES_VOLUME_SERVICE_NAME = "wattswarm_pg_data";
const DEFAULT_COMMAND = "help";
const RELEASE_ENV_TEMPLATE_PATH = path.join(PACKAGE_ROOT, ".env.release");
const NATIVE_ENV_TEMPLATE_PATH = path.join(PACKAGE_ROOT, ".env.native");
const CLI_ENTRY_PATH = path.join(PACKAGE_ROOT, "bin", "wattetheria.js");
const DEPLOYMENT_RUNTIME_ENV_KEY = "WATTETHERIA_DEPLOYMENT_RUNTIME";
const DOCKER_RUNTIME = "docker";
const NATIVE_RUNTIME = "native";
const DEPLOYMENT_RUNTIMES = new Set([DOCKER_RUNTIME, NATIVE_RUNTIME]);
const IMAGE_KEYS = [
  "WATTETHERIA_KERNEL_IMAGE",
  "WATTSWARM_KERNEL_IMAGE",
  "WATTSWARM_RUNTIME_IMAGE",
  "WATTSWARM_WORKER_IMAGE"
];
const HOST_STATE_DIR_KEYS = ["WATTETHERIA_HOST_STATE_DIR", "WATTSWARM_HOST_STATE_DIR"];
const SKIN_FILES_HOST_DIR_KEY = "WATTETHERIA_SKIN_FILES_HOST_DIR";
const RELEASE_CONTAINER_STATE_UID = "10001";
const RELEASE_DEPLOY_DIRECTORY_MODE = 0o777;
const RELEASE_DEPLOY_FILE_MODE = 0o666;
const HTTP_CHECK_REQUEST_TIMEOUT_MS = 5000;
const REGISTRY_TAG_PAGE_SIZE = 1000;
const DOCKER_INSTALL_URLS = {
  darwin: "https://www.docker.com/products/docker-desktop/",
  win32: "https://www.docker.com/products/docker-desktop/",
  linux: "https://docs.docker.com/engine/install/"
};
const WINDOWS_DOCKER_CANDIDATES = [
  "C:\\Program Files\\Docker\\Docker\\resources\\bin\\docker.exe",
  "C:\\Program Files\\Docker\\cli-plugins\\docker.exe"
];
const RUST_CLI_BASE_NAME = "wattetheria-client-cli";
const NATIVE_CLI_PACKAGE_PREFIX = "@wattetheria/cli";
const NATIVE_ARCH_ALIASES = new Map([
  ["x64", "x64"],
  ["arm64", "arm64"]
]);
const BANNER_COMMANDS = new Set([
  "help",
  "setup",
  "install",
  "start",
  "up",
  "update",
  "restart",
  "stop",
  "down",
  "uninstall"
]);
const ANSI_ORANGE = "\x1b[38;5;166m";
const ANSI_MUTED = "\x1b[38;5;244m";
const ANSI_RESET = "\x1b[0m";

function printHelp() {
  console.log(`Wattetheria CLI ${PACKAGE_JSON.version}

Usage:
  npx wattetheria [command] [options]
  npx wattetheria setup
  npx wattetheria install

Commands:
  version     Show Wattetheria release version
  images      Show configured release images
  cli update  Update the Wattetheria CLI package via npm install -g wattetheria@latest
  setup       Install the local stack and finish first-time runtime/MCP setup
  install     Prepare deployment and start the stack (Docker images or native binaries)
  start       Start an existing deployment
  status      Show service status
  update      Update native binaries or GHCR images, then restart
  restart     Recreate and restart the deployment
  stop        Stop the deployment
  uninstall   Stop the deployment and optionally remove volumes
  logs        Show service logs
  mcp-proxy   Run stdio MCP proxy for the local Wattetheria node
  mcp url     Print the remote MCP secret URL
  mcp rotate  Rotate the remote MCP secret URL and revoke MCP subscriptions
  doctor      Run native node diagnostics
  help        Show this help

Options:
  --version, -v          Alias for \`version\`
  --cli                  With \`version\`, show deployment CLI version instead
  --images               With \`version\`, print configured image refs
  --dir <path>           Deployment directory (default: ${DEFAULT_DEPLOY_DIR})
  --runtime <name>       With install or setup: docker (default) or native
                         (native runs local binaries on SQLite, no Docker)
  --project-name <name>  Docker compose project name (default: ${DEFAULT_PROJECT_NAME})
  --tag <tag>            Override all release image tags
  --force                Refresh deployment defaults and compose assets
  --no-health-checks     Skip HTTP health checks
  --volumes              With uninstall, remove named docker volumes
  --purge                With uninstall, remove ~/.wattetheria and PostgreSQL data
  --data-dir <path>      With mcp-proxy, doctor, or network, override node state
  --control-plane <url>  With mcp-proxy or doctor, override local control-plane endpoint

Network:
  network <command> [options]

  Commands:
    authority-init       Initialize the dedicated Network Authority DID
    authority-show       Show the Network Authority public identity
    create-request       Create a signed autonomous-network registration request
    inspect-request      Verify and inspect a registration request
    export-trust-bundle  Export the mainnet trust anchor
    issue-credential     Issue a Network Membership Credential
    verify-credential    Verify a membership credential and its evidence
    import-credential    Verify and store a membership credential
    list-credentials     List locally stored membership credentials
    revoke-credential    Sign and store a credential revocation
    verify-revocation    Verify a signed credential revocation
    import-revocation    Verify and apply a credential revocation
`);
}

function throwCommandSuggestion(argv) {
  if (argv[0] === "wallet") {
    throw new Error(
      "Unknown command: wallet. Use the local node console Wallet page or wallet control-plane routes for payment account setup."
    );
  }
}

function parseArgs(argv) {
  let command = DEFAULT_COMMAND;
  let index = 0;
  if (argv[0] === "--version" || argv[0] === "-v") {
    command = "version";
    index = 1;
  } else if (argv[0] && !argv[0].startsWith("-")) {
    command = argv[0];
    index = 1;
  }

  const options = {
    dir: DEFAULT_DEPLOY_DIR,
    projectName: DEFAULT_PROJECT_NAME,
    tag: null,
    force: false,
    healthChecks: true,
    volumes: false,
    purge: false,
    dataDir: null,
    controlPlane: null,
    runtime: null,
    composeArgs: [],
    versionTarget: "release",
    includeImages: false
  };

  while (index < argv.length) {
    const arg = argv[index];
    if (arg === "--dir") {
      options.dir = requireValue(arg, argv[++index]);
    } else if (arg === "--runtime") {
      options.runtime = requireValue(arg, argv[++index]);
      if (!DEPLOYMENT_RUNTIMES.has(options.runtime)) {
        throw new Error(`Invalid --runtime: ${options.runtime}. Use docker or native.`);
      }
    } else if (arg === "--project-name") {
      options.projectName = requireValue(arg, argv[++index]);
    } else if (arg === "--tag") {
      options.tag = requireValue(arg, argv[++index]);
    } else if (arg === "--force") {
      options.force = true;
    } else if (arg === "--no-health-checks") {
      options.healthChecks = false;
    } else if (arg === "--cli") {
      options.versionTarget = "cli";
    } else if (arg === "--images") {
      options.includeImages = true;
    } else if (arg === "--volumes") {
      options.volumes = true;
    } else if (arg === "--purge") {
      options.purge = true;
    } else if (arg === "--data-dir") {
      options.dataDir = requireValue(arg, argv[++index]);
    } else if (arg === "--control-plane") {
      options.controlPlane = requireValue(arg, argv[++index]);
    } else if (arg === "--") {
      options.composeArgs = argv.slice(index + 1);
      break;
    } else if (command === "logs") {
      options.composeArgs.push(arg);
    } else if (command === "help") {
      break;
    } else {
      throw new Error(`Unknown option: ${arg}`);
    }
    index += 1;
  }

  return { command, options };
}

function requireValue(flag, value) {
  if (!value || value.startsWith("-")) {
    throw new Error(`Missing value for ${flag}`);
  }
  return value;
}

function getDockerInstallUrl() {
  return DOCKER_INSTALL_URLS[process.platform] || DOCKER_INSTALL_URLS.linux;
}

function getDockerCandidates() {
  if (process.platform === "win32") {
    return ["docker", ...WINDOWS_DOCKER_CANDIDATES];
  }
  return ["docker"];
}

function resolveDockerCommand() {
  for (const candidate of getDockerCandidates()) {
    const result = spawnSync(candidate, ["--version"], { stdio: "ignore" });
    if (!result.error && result.status === 0) {
      return candidate;
    }
  }
  return "";
}

function getGitRevision() {
  if (typeof PACKAGE_JSON.gitHead === "string" && PACKAGE_JSON.gitHead.trim()) {
    return PACKAGE_JSON.gitHead.trim();
  }

  const result = spawnSync("git", ["rev-parse", "--short=7", "HEAD"], {
    cwd: PACKAGE_ROOT,
    stdio: "pipe",
    encoding: "utf8"
  });
  if (result.error || result.status !== 0) {
    return "";
  }
  return (result.stdout || "").trim();
}

function extractImageTag(imageRef) {
  if (!imageRef) {
    return "";
  }
  const lastColon = imageRef.lastIndexOf(":");
  const lastSlash = imageRef.lastIndexOf("/");
  if (lastColon <= lastSlash) {
    return "";
  }
  return imageRef.slice(lastColon + 1).trim();
}

function stripImageTag(imageRef) {
  if (!imageRef) {
    return "";
  }
  const lastColon = imageRef.lastIndexOf(":");
  const lastSlash = imageRef.lastIndexOf("/");
  if (lastColon <= lastSlash) {
    return imageRef.trim();
  }
  return imageRef.slice(0, lastColon).trim();
}

function parseImageReference(imageRef) {
  const normalized = stripImageTag(imageRef);
  if (!normalized) {
    throw new Error(`Invalid image reference: ${imageRef}`);
  }

  const segments = normalized.split("/");
  const first = segments[0];
  const hasExplicitRegistry = first.includes(".") || first.includes(":") || first === "localhost";
  const registry = hasExplicitRegistry ? first : "registry-1.docker.io";
  const repositorySegments = hasExplicitRegistry ? segments.slice(1) : segments;
  if (repositorySegments.length === 0) {
    throw new Error(`Invalid image repository: ${imageRef}`);
  }

  if (!hasExplicitRegistry && repositorySegments.length === 1) {
    repositorySegments.unshift("library");
  }

  return {
    registry,
    repository: repositorySegments.join("/")
  };
}

function parseReleaseTag(tag) {
  const match = /^v?(\d+)\.(\d+)\.(\d+)(?:-([0-9A-Za-z.-]+))?$/.exec((tag || "").trim());
  if (!match) {
    return null;
  }
  return {
    raw: tag,
    major: Number.parseInt(match[1], 10),
    minor: Number.parseInt(match[2], 10),
    patch: Number.parseInt(match[3], 10),
    prerelease: match[4] || ""
  };
}

function compareReleaseTags(left, right) {
  const a = parseReleaseTag(left);
  const b = parseReleaseTag(right);
  if (!a && !b) {
    return String(left).localeCompare(String(right));
  }
  if (!a) {
    return -1;
  }
  if (!b) {
    return 1;
  }
  for (const key of ["major", "minor", "patch"]) {
    if (a[key] !== b[key]) {
      return a[key] - b[key];
    }
  }
  if (!a.prerelease && b.prerelease) {
    return 1;
  }
  if (a.prerelease && !b.prerelease) {
    return -1;
  }
  return a.prerelease.localeCompare(b.prerelease);
}

function parseAuthChallenge(header) {
  if (!header) {
    return null;
  }
  const match = /^Bearer\s+(.*)$/i.exec(header.trim());
  if (!match) {
    return null;
  }
  const params = new Map();
  for (const [, key, value] of match[1].matchAll(/([a-zA-Z_]+)="([^"]*)"/g)) {
    params.set(key, value);
  }
  const realm = params.get("realm");
  if (!realm) {
    return null;
  }
  return {
    realm,
    service: params.get("service") || "",
    scope: params.get("scope") || ""
  };
}

async function fetchRegistryAccessToken(challenge) {
  const url = new URL(challenge.realm);
  if (challenge.service) {
    url.searchParams.set("service", challenge.service);
  }
  if (challenge.scope) {
    url.searchParams.set("scope", challenge.scope);
  }

  const response = await fetch(url, { method: "GET" });
  if (!response.ok) {
    throw new Error(`Failed to resolve registry token: ${response.status} ${response.statusText}`);
  }
  const payload = await response.json();
  const token = payload.token || payload.access_token;
  if (!token) {
    throw new Error("Registry token response did not contain an access token.");
  }
  return token;
}

async function fetchRegistryResponse(url, token = "") {
  const headers = {
    Accept: "application/json"
  };
  if (token) {
    headers.Authorization = `Bearer ${token}`;
  }
  const response = await fetch(url, { method: "GET", headers });
  if (response.status === 401 && !token) {
    const challenge = parseAuthChallenge(response.headers.get("www-authenticate"));
    if (!challenge) {
      throw new Error(`Registry authentication challenge is missing for ${url}`);
    }
    const resolvedToken = await fetchRegistryAccessToken(challenge);
    return fetchRegistryResponse(url, resolvedToken);
  }
  if (!response.ok) {
    throw new Error(`Registry request failed for ${url}: ${response.status} ${response.statusText}`);
  }
  return response;
}

function resolveRegistryNextPage(linkHeader, currentUrl) {
  if (!linkHeader) {
    return "";
  }
  const match = /<([^>]+)>;\s*rel="next"/i.exec(linkHeader);
  if (!match) {
    return "";
  }
  return new URL(match[1], currentUrl).toString();
}

async function listPublishedImageTags(imageRef) {
  const { registry, repository } = parseImageReference(imageRef);
  const collected = new Set();
  let nextUrl = `https://${registry}/v2/${repository}/tags/list?n=${REGISTRY_TAG_PAGE_SIZE}`;
  while (nextUrl) {
    const response = await fetchRegistryResponse(nextUrl);
    const payload = await response.json();
    for (const tag of payload.tags || []) {
      if (tag && tag.trim()) {
        collected.add(tag.trim());
      }
    }
    nextUrl = resolveRegistryNextPage(response.headers.get("link"), nextUrl);
  }
  return [...collected];
}

function findLatestCommonReleaseTag(tagLists) {
  if (tagLists.length === 0) {
    return "";
  }
  const [first, ...rest] = tagLists.map((tags) => new Set(tags));
  const common = [...first].filter((tag) => rest.every((tags) => tags.has(tag)));
  const releaseCandidates = common
    .map((tag) => ({ tag, parsed: parseReleaseTag(tag) }))
    .filter((entry) => entry.parsed);
  const stableCandidates = releaseCandidates.filter((entry) => !entry.parsed.prerelease);
  const ranked = (stableCandidates.length > 0 ? stableCandidates : releaseCandidates)
    .map((entry) => entry.tag)
    .sort(compareReleaseTags);
  return ranked.at(-1) || "";
}

function resolveEnvReference(value, envMap, seen = new Set()) {
  if (!value) {
    return "";
  }
  return value.replace(/\$\{([^}:]+)(?::-([^}]*))?\}/g, (_match, key, fallback = "") => {
    if (seen.has(key)) {
      return fallback;
    }
    const resolved = envMap.get(key);
    if (!resolved || !resolved.trim()) {
      return fallback;
    }
    const nextSeen = new Set(seen);
    nextSeen.add(key);
    return resolveEnvReference(resolved, envMap, nextSeen);
  });
}

function getReleaseImageMap(filePath) {
  const envMap = readEnvFile(filePath);
  const images = new Map();
  for (const key of IMAGE_KEYS) {
    const rawValue = envMap.get(key);
    if (!rawValue) {
      continue;
    }
    images.set(key, resolveEnvReference(rawValue.trim(), envMap));
  }
  return images;
}

function getReleaseImageMapFromEnv(envMap) {
  const images = new Map();
  for (const key of IMAGE_KEYS) {
    const rawValue = envMap.get(key);
    if (!rawValue) {
      continue;
    }
    images.set(key, resolveEnvReference(rawValue.trim(), envMap));
  }
  return images;
}

function defaultEnvMap() {
  if (!fs.existsSync(RELEASE_ENV_TEMPLATE_PATH)) {
    throw new Error(`Release env template is missing: ${RELEASE_ENV_TEMPLATE_PATH}`);
  }
  return readEnvFile(RELEASE_ENV_TEMPLATE_PATH);
}

function getReleaseSource(options) {
  const deployEnvPath = envFilePath(options);
  if (fs.existsSync(deployEnvPath)) {
    return {
      kind: "deployment",
      path: deployEnvPath
    };
  }
  return {
    kind: "uninitialized",
    path: deployEnvPath
  };
}

function getReleaseVersionInfo(options) {
  const source = getReleaseSource(options);
  if (source.kind === "deployment" && deploymentRuntimeFromEnv(readEnvFile(source.path)) === NATIVE_RUNTIME) {
    return {
      version: `${PACKAGE_JSON.version} (native)`,
      images: new Map(),
      source,
      native: true
    };
  }
  const images = source.kind === "deployment"
    ? getReleaseImageMap(source.path)
    : getReleaseImageMapFromEnv(defaultEnvMap());
  const tags = IMAGE_KEYS
    .map((key) => extractImageTag(images.get(key)))
    .filter(Boolean);
  const version = source.kind === "uninitialized"
    ? "uninitialized"
    : (tags.length === IMAGE_KEYS.length && new Set(tags).size === 1
        ? tags[0]
        : "custom");
  return {
    version,
    images,
    source
  };
}

function formatReleaseVersionString(options) {
  const revision = getGitRevision();
  const releaseVersion = getReleaseVersionInfo(options).version;
  if (revision) {
    return `Wattetheria ${releaseVersion} (${revision})`;
  }
  return `Wattetheria ${releaseVersion}`;
}

function formatCliVersionString() {
  const revision = getGitRevision();
  if (revision) {
    return `Wattetheria CLI ${PACKAGE_JSON.version} (${revision})`;
  }
  return `Wattetheria CLI ${PACKAGE_JSON.version}`;
}

function npmCommandName() {
  return process.platform === "win32" ? "npm.cmd" : "npm";
}

function npxCommandName() {
  return process.platform === "win32" ? "npx.cmd" : "npx";
}

function runNpm(args, options = {}) {
  return spawnSync(npmCommandName(), args, {
    ...options,
    shell: process.platform === "win32"
  });
}

function formatCliUpdateCommand() {
  return "npm install -g wattetheria@latest";
}

function parseVersion(version) {
  const match = String(version).trim().match(/^(\d+)\.(\d+)\.(\d+)(?:[-+].*)?$/);
  if (!match) {
    throw new Error(`Invalid Wattetheria CLI version: ${version}`);
  }
  return match.slice(1).map((part) => Number.parseInt(part, 10));
}

function compareVersions(left, right) {
  const leftParts = parseVersion(left);
  const rightParts = parseVersion(right);
  for (let index = 0; index < leftParts.length; index += 1) {
    if (leftParts[index] < rightParts[index]) {
      return -1;
    }
    if (leftParts[index] > rightParts[index]) {
      return 1;
    }
  }
  return 0;
}

function latestPublishedCliVersion() {
  const result = runNpm(["view", "wattetheria", "version"], {
    encoding: "utf8"
  });
  if (result.error) {
    throw new Error(`Failed to query latest Wattetheria CLI version: ${result.error.message}`);
  }
  if (result.status !== 0) {
    const detail = String(result.stderr || "").trim();
    throw new Error(
      detail
        ? `Failed to query latest Wattetheria CLI version from npm: ${detail}`
        : "Failed to query latest Wattetheria CLI version from npm."
    );
  }
  const version = result.stdout.trim();
  parseVersion(version);
  return version;
}

function ensureCliVersionIsLatest(commandName = "install") {
  const current = PACKAGE_JSON.version;
  const latest = latestPublishedCliVersion();
  if (compareVersions(current, latest) >= 0) {
    return;
  }
  throw new Error([
    "Wattetheria CLI is outdated.",
    `Current: ${current}`,
    `Latest:  ${latest}`,
    "",
    "Update the CLI first:",
    "  wattetheria cli update",
    "",
    "Then rerun:",
    `  wattetheria ${commandName}`
  ].join("\n"));
}

function formatBanner(options) {
  const wordmark = [
    " __        __    _   _      _   _               _       ",
    " \\ \\      / /_ _| |_| |_ ___| |_| |__   ___ _ __(_) __ _ ",
    "  \\ \\ /\\ / / _` | __| __/ _ \\ __| '_ \\ / _ \\ '__| |/ _` |",
    "   \\ V  V / (_| | |_| ||  __/ |_| | | |  __/ |  | | (_| |",
    "    \\_/\\_/ \\__,_|\\__|\\__\\___|\\__|_| |_|\\___|_|  |_|\\__,_|"
  ].join("\n");
  const subtitle = `${formatReleaseVersionString(options)} - local agent runtime, swarm sync, external agent reach`;

  if (!supportsBannerColor()) {
    return `${wordmark}\n${subtitle}`;
  }
  return `${ANSI_ORANGE}${wordmark}${ANSI_RESET}\n${ANSI_MUTED}${subtitle}${ANSI_RESET}`;
}

function formatDockerStatusMessage(status) {
  const installUrl = status.installUrl || getDockerInstallUrl();
  switch (status.code) {
    case "missing-docker":
      if (process.platform === "linux") {
        return [
          "Docker runtime not found.",
          "Install Docker Engine or another Docker-compatible runtime, then run the command again.",
          `Install guide: ${installUrl}`
        ].join("\n");
      }
      return [
        "Docker runtime not found.",
        "Install Docker Desktop or another Docker-compatible runtime, then run the command again.",
        process.platform === "win32"
          ? "If you just installed Docker Desktop, open a new PowerShell window and retry."
          : "",
        `Download: ${installUrl}`
      ].filter(Boolean).join("\n");
    case "missing-compose":
      return [
        "Docker Compose v2 is required.",
        process.platform === "linux"
          ? "Install or upgrade Docker Engine/Compose so `docker compose` is available."
          : "Install or upgrade Docker Desktop so `docker compose` is available.",
        `Help: ${installUrl}`
      ].join("\n");
    case "daemon-unreachable":
      return [
        "Docker is installed but the daemon is not reachable.",
        "Start Docker Desktop or your Docker service, wait until it is ready, then retry."
      ].join("\n");
    default:
      return "Docker runtime check failed.";
  }
}

function getDockerStatus() {
  const installUrl = getDockerInstallUrl();
  const dockerCommand = resolveDockerCommand();
  if (!dockerCommand) {
    return {
      ready: false,
      code: "missing-docker",
      installUrl
    };
  }

  const compose = spawnSync(dockerCommand, ["compose", "version"], {
    stdio: "ignore"
  });
  if (compose.error || compose.status !== 0) {
    return {
      ready: false,
      code: "missing-compose",
      installUrl,
      dockerCommand
    };
  }

  const info = spawnSync(dockerCommand, ["info"], { stdio: "ignore" });
  if (info.error || info.status !== 0) {
    return {
      ready: false,
      code: "daemon-unreachable",
      installUrl,
      dockerCommand
    };
  }

  return {
    ready: true,
    dockerCommand
  };
}

function isInteractiveTerminal() {
  return Boolean(process.stdin.isTTY && process.stdout.isTTY);
}

function openUrl(url) {
  let command;
  let args;
  if (process.platform === "darwin") {
    command = "open";
    args = [url];
  } else if (process.platform === "win32") {
    command = "cmd";
    args = ["/c", "start", "", url];
  } else {
    command = "xdg-open";
    args = [url];
  }

  const result = spawnSync(command, args, { stdio: "ignore" });
  return !result.error && result.status === 0;
}

async function promptForDockerSetup(status) {
  const installUrl = status.installUrl || getDockerInstallUrl();
  const rl = createInterface({
    input: process.stdin,
    output: process.stdout
  });

  try {
    while (true) {
      console.log("");
      console.log("Wattetheria needs Docker before it can install the local stack.");
      console.log(formatDockerStatusMessage(status));
      console.log("");
      console.log("1. Open runtime install guide");
      console.log("2. Retry Docker check");
      console.log("3. Cancel");

      const answer = (await rl.question("Select an option [1-3]: ")).trim();
      if (answer === "1") {
        const opened = openUrl(installUrl);
        console.log(opened ? "Opened Docker install page." : `Open this URL in your browser: ${installUrl}`);
        continue;
      }
      if (answer === "2") {
        return;
      }
      if (answer === "3" || answer === "") {
        throw new Error(formatDockerStatusMessage(status));
      }
      console.log("Please choose 1, 2, or 3.");
    }
  } finally {
    rl.close();
  }
}

async function ensureDockerAvailable(options = {}) {
  const interactive = Boolean(options.interactive);
  while (true) {
    const status = getDockerStatus();
    if (status.ready) {
      return status;
    }
    if (!interactive || !isInteractiveTerminal()) {
      throw new Error(formatDockerStatusMessage(status));
    }
    await promptForDockerSetup(status);
  }
}

function refreshDeploymentComposeAsset(templatePath, targetPath, options) {
  if (!fs.existsSync(targetPath)) {
    fs.copyFileSync(templatePath, targetPath);
    return;
  }

  const template = fs.readFileSync(templatePath, "utf8");
  const current = fs.readFileSync(targetPath, "utf8");
  if (!options.force && current === template) {
    return;
  }

  if (current !== template) {
    const timestamp = new Date().toISOString().replace(/[:.]/g, "-");
    const backupPath = `${targetPath}.bak-${timestamp}`;
    fs.copyFileSync(targetPath, backupPath);
    console.log(`Backed up previous deployment compose: ${backupPath}`);
  }

  fs.copyFileSync(templatePath, targetPath);
  console.log("Refreshed deployment compose from current CLI package.");
}

function ensureDeploymentAssets(options) {
  fs.mkdirSync(options.dir, { recursive: true });

  const templateComposePath = path.join(PACKAGE_ROOT, "docker-compose.release.yml");
  const targetEnvPath = envFilePath(options);
  const targetComposePath = composeFilePath(options);

  if (options.force || !fs.existsSync(targetEnvPath)) {
    writeEnvFile(targetEnvPath, defaultEnvMap());
  } else {
    mergeNewDefaultKeys(targetEnvPath);
  }
  refreshDeploymentComposeAsset(templateComposePath, targetComposePath, options);

  const envMap = readEnvFile(targetEnvPath);
  const envFileName = path.basename(targetEnvPath);
  envMap.set("WATTETHERIA_COMPOSE_ENV_FILE", envFileName);
  envMap.set("WATTETHERIA_DEPLOY_DIR", ".");
  envMap.set("WATTETHERIA_RUNTIME_ENV_FILE", `/var/lib/wattetheria-deploy/${envFileName}`);
  envMap.set(DEPLOYMENT_RUNTIME_ENV_KEY, DOCKER_RUNTIME);
  ensureDatabasePassword(envMap);
  if (options.tag) {
    pinImageTags(envMap, options.tag);
  }
  ensureHostStateDirectories(options.dir, envMap);
  envMap.set(SKIN_FILES_HOST_DIR_KEY, skinFilesHostDir(options.dir, envMap));
  writeEnvFile(targetEnvPath, envMap);
  ensureReleaseDeployDirectoryAccess(options.dir);
}

// A Docker node saves skin pictures under its state directory, which is mounted from the host.
// The agent runs on the host, so the node is told where that folder is there.
function skinFilesHostDir(baseDir, envMap) {
  const stateDir = getEnvValue(envMap, "WATTETHERIA_HOST_STATE_DIR", "./data/wattetheria");
  return path.join(resolveConfiguredPath(baseDir, stateDir), "skins");
}

function ensureNativeDeploymentAssets(options) {
  fs.mkdirSync(options.dir, { recursive: true });
  const targetEnvPath = envFilePath(options);
  const templateMap = readEnvFile(NATIVE_ENV_TEMPLATE_PATH);
  if (options.force || !fs.existsSync(targetEnvPath)) {
    writeEnvFile(targetEnvPath, templateMap);
  } else {
    mergeNewDefaultKeys(targetEnvPath, templateMap);
  }
  const envMap = readEnvFile(targetEnvPath);
  envMap.set(DEPLOYMENT_RUNTIME_ENV_KEY, NATIVE_RUNTIME);
  envMap.set("WATTSWARM_STORAGE_BACKEND", "sqlite");
  ensureHostStateDirectories(options.dir, envMap);
  writeEnvFile(targetEnvPath, envMap);
}

function resolveNativeBinaries() {
  return native.resolveNativeBinaries([
    process.env.WATTETHERIA_NATIVE_BIN_DIR,
    nativeRelease.currentNativeBinDir(),
    nativePackageBinDir(),
    bundledNativeBinDir()
  ]);
}

async function ensureNativeBinaries() {
  if (process.env.WATTETHERIA_NATIVE_BIN_DIR) {
    return resolveNativeBinaries();
  }
  const release = nativeRelease.ensureLatestNativeBinaries({ runNpm });
  console.log(`Using Wattetheria native release ${release.version} (${release.platformKey}).`);
  return resolveNativeBinaries();
}

function nativeDeploymentConfig(options, { resolveBinaries = true } = {}) {
  const envPath = envFilePath(options);
  if (!fs.existsSync(envPath)) {
    throw new Error("Deployment is not initialized. Run install first.");
  }
  const dir = path.resolve(options.dir);
  const rawEnv = readEnvFile(envPath);
  const env = new Map(
    [...rawEnv].map(([key, value]) => [key, resolveEnvReference(value, rawEnv)])
  );
  return {
    dir,
    env,
    envFilePath: path.resolve(envPath),
    wattetheriaDataDir: resolveConfiguredPath(
      dir,
      getEnvValue(env, "WATTETHERIA_HOST_STATE_DIR", "./data/wattetheria")
    ),
    wattswarmStateDir: resolveConfiguredPath(
      dir,
      getEnvValue(env, "WATTSWARM_HOST_STATE_DIR", "./data/wattswarm")
    ),
    binaries: resolveBinaries ? resolveNativeBinaries() : null
  };
}

function envFilePath(options) {
  return path.join(options.dir, ".env");
}

function composeFilePath(options) {
  return path.join(options.dir, "docker-compose.yml");
}

// Deployments created before WATTETHERIA_DEPLOYMENT_RUNTIME existed are Docker.
function deploymentRuntimeFromEnv(envMap) {
  const configured = (envMap.get(DEPLOYMENT_RUNTIME_ENV_KEY) || "").trim();
  if (!configured) {
    return DOCKER_RUNTIME;
  }
  if (!DEPLOYMENT_RUNTIMES.has(configured)) {
    throw new Error(
      `Invalid ${DEPLOYMENT_RUNTIME_ENV_KEY}=${configured} in deployment env. Use docker or native.`
    );
  }
  return configured;
}

// The deployment env is authoritative; without it the runtime is inferred
// from what each runtime leaves in the deployment directory.
function existingDeploymentRuntime(options) {
  const envPath = envFilePath(options);
  if (fs.existsSync(envPath)) {
    return deploymentRuntimeFromEnv(readEnvFile(envPath));
  }
  if (fs.existsSync(composeFilePath(options))) {
    return DOCKER_RUNTIME;
  }
  return native.hasNativeArtifacts(path.resolve(options.dir)) ? NATIVE_RUNTIME : "";
}

function requireDeploymentRuntime(options) {
  const runtime = existingDeploymentRuntime(options);
  if (!runtime) {
    throw new Error(
      `No Wattetheria deployment found in ${options.dir}. Run \`wattetheria install\` first.`
    );
  }
  if (options.runtime && options.runtime !== runtime) {
    throw new Error(`The deployment in ${options.dir} uses the ${runtime} runtime, not ${options.runtime}.`);
  }
  return runtime;
}

// Install and setup accept --runtime; every other command follows the runtime
// recorded in the deployment env.
function deploymentRuntime(options) {
  const existing = existingDeploymentRuntime(options);
  if (options.runtime && existing && options.runtime !== existing) {
    throw new Error([
      `A ${existing} deployment already exists in ${options.dir}.`,
      `Uninstall it first, or pass --dir <path> to create a separate ${options.runtime} deployment.`
    ].join("\n"));
  }
  return options.runtime || existing || DOCKER_RUNTIME;
}

function deploymentState(dir = DEFAULT_DEPLOY_DIR) {
  const envPath = path.join(dir, ".env");
  const composePath = path.join(dir, "docker-compose.yml");
  const stateDir = fs.existsSync(envPath)
    ? resolveConfiguredPath(
        dir,
        getEnvValue(readEnvFile(envPath), "WATTETHERIA_HOST_STATE_DIR", "./data/wattetheria")
      )
    : path.join(dir, "data", "wattetheria");
  const tokenPath = path.join(stateDir, "control.token");
  const runtime = existingDeploymentRuntime({ dir }) || DOCKER_RUNTIME;
  return {
    dir,
    envPath,
    composePath,
    stateDir,
    tokenPath,
    runtime,
    installed: fs.existsSync(envPath) || fs.existsSync(composePath) || fs.existsSync(tokenPath),
    runnable: fs.existsSync(envPath)
      && (runtime === NATIVE_RUNTIME || fs.existsSync(composePath))
  };
}

function readEnvFile(filePath) {
  const envMap = new Map();
  const content = fs.readFileSync(filePath, "utf8");
  for (const rawLine of content.split(/\r?\n/)) {
    const line = rawLine.trim();
    if (!line || line.startsWith("#")) {
      continue;
    }
    const separator = rawLine.indexOf("=");
    if (separator < 0) {
      continue;
    }
    const key = rawLine.slice(0, separator).trim();
    const value = rawLine.slice(separator + 1);
    envMap.set(key, value);
  }
  return envMap;
}

function writeEnvFile(filePath, envMap) {
  const lines = [];
  for (const [key, value] of envMap.entries()) {
    lines.push(`${key}=${value}`);
  }
  fs.writeFileSync(filePath, `${lines.join("\n")}\n`);
}

function mergeNewDefaultKeys(targetPath, templateMap = defaultEnvMap()) {
  const targetMap = readEnvFile(targetPath);
  let added = 0;
  for (const [key, value] of templateMap.entries()) {
    if (!targetMap.has(key)) {
      targetMap.set(key, value);
      added += 1;
    }
  }
  if (added > 0) {
    writeEnvFile(targetPath, targetMap);
    console.log(`Merged ${added} new config key(s) from updated template.`);
  }
}

function ensureDatabasePassword(envMap) {
  const placeholder = "replace-with-strong-password";
  const current = envMap.get("WATTSWARM_PG_PASSWORD");
  if (!current || current === placeholder) {
    envMap.set("WATTSWARM_PG_PASSWORD", randomPassword());
  }
}

function ensureHostStateDirectories(baseDir, envMap) {
  for (const key of HOST_STATE_DIR_KEYS) {
    const configured = envMap.get(key);
    if (!configured || !configured.trim()) {
      continue;
    }
    const resolved = path.isAbsolute(configured)
      ? configured
      : path.resolve(baseDir, configured);
    fs.mkdirSync(resolved, { recursive: true });
  }
}

function ensureReleaseDeployDirectoryAccess(deployDir) {
  if (process.platform !== "linux") {
    return;
  }
  if (grantReleaseDeployDirectoryAcl(deployDir)) {
    return;
  }
  try {
    chmodReleaseDeployDirectoryTree(deployDir);
  } catch (error) {
    throw new Error(
      [
        `Unable to prepare release deploy directory for container writes: ${deployDir}`,
        `Grant UID ${RELEASE_CONTAINER_STATE_UID} read/write access to the deploy directory, then rerun setup.`,
        `Original error: ${error.message}`
      ].join("\n")
    );
  }
}

function grantReleaseDeployDirectoryAcl(deployDir) {
  if (process.platform !== "linux") {
    return false;
  }
  const result = spawnSync(
    "sh",
    [
      "-c",
      [
        `setfacl -R -m "u:${RELEASE_CONTAINER_STATE_UID}:rwx" "$1"`,
        "&&",
        `find "$1" -type d -exec setfacl -m "d:u:${RELEASE_CONTAINER_STATE_UID}:rwx" {} +`
      ].join(" "),
      "sh",
      deployDir
    ],
    { stdio: "ignore" }
  );
  return result.status === 0;
}

function chmodReleaseDeployDirectoryTree(deployDir) {
  chmodReleaseDeployPath(deployDir);
  for (const entry of fs.readdirSync(deployDir, { withFileTypes: true })) {
    chmodReleaseDeployEntry(path.join(deployDir, entry.name), entry);
  }
}

function chmodReleaseDeployEntry(entryPath, entry) {
  if (entry.isSymbolicLink()) {
    return;
  }
  chmodReleaseDeployPath(entryPath);
  if (!entry.isDirectory()) {
    return;
  }
  for (const child of fs.readdirSync(entryPath, { withFileTypes: true })) {
    chmodReleaseDeployEntry(path.join(entryPath, child.name), child);
  }
}

function chmodReleaseDeployPath(targetPath) {
  const stat = fs.lstatSync(targetPath);
  const mode = stat.isDirectory()
    ? stat.mode | RELEASE_DEPLOY_DIRECTORY_MODE
    : stat.mode | RELEASE_DEPLOY_FILE_MODE;
  fs.chmodSync(targetPath, mode);
}

async function syncImageTagsToLatestPublishedRelease(options) {
  if (options.tag) {
    return options.tag;
  }

  const targetPath = envFilePath(options);
  const targetMap = readEnvFile(targetPath);
  const images = getReleaseImageMapFromEnv(targetMap);
  const missing = IMAGE_KEYS.filter((key) => !images.get(key));
  if (missing.length > 0) {
    throw new Error(`Release image refs are missing from deployment env: ${missing.join(", ")}`);
  }

  const tagLists = [];
  for (const key of IMAGE_KEYS) {
    const imageRef = images.get(key);
    const tags = await listPublishedImageTags(imageRef);
    if (tags.length === 0) {
      throw new Error(`No published tags found for ${stripImageTag(imageRef)}`);
    }
    tagLists.push(tags);
  }

  const latestTag = findLatestCommonReleaseTag(tagLists);
  if (!latestTag) {
    throw new Error(
      "Could not find a shared published release tag across all configured images."
    );
  }

  const currentTag = targetMap.get("RELEASE_TAG") || "";
  if (currentTag.trim() !== latestTag) {
    targetMap.set("RELEASE_TAG", latestTag);
  }

  let changed = false;
  for (const key of IMAGE_KEYS) {
    const current = targetMap.get(key);
    if (!current) {
      continue;
    }
    const next = `${stripImageTag(resolveEnvReference(current.trim(), targetMap))}:${latestTag}`;
    if (resolveEnvReference(current.trim(), targetMap) !== next) {
      targetMap.set(key, next);
      changed = true;
    }
  }
  if (changed || currentTag.trim() !== latestTag) {
    writeEnvFile(targetPath, targetMap);
    console.log(`Resolved latest published release tag ${latestTag}.`);
  } else {
    console.log(`Release images are already pinned to latest published tag ${latestTag}.`);
  }
  return latestTag;
}

function pinImageTags(envMap, tag) {
  for (const key of IMAGE_KEYS) {
    if (!envMap.has(key)) {
      continue;
    }
    const current = envMap.get(key);
    const index = current.lastIndexOf(":");
    if (index <= current.lastIndexOf("/")) {
      envMap.set(key, `${current}:${tag}`);
    } else {
      envMap.set(key, `${current.slice(0, index + 1)}${tag}`);
    }
  }
}

function randomPassword() {
  return crypto
    .randomBytes(24)
    .toString("base64")
    .replace(/\+/g, "A")
    .replace(/\//g, "B")
    .replace(/=/g, "");
}

function runCompose(options, args, capture = false) {
  const dockerCommand = resolveDockerCommand() || "docker";
  const result = spawnSync(
    dockerCommand,
    [
      "compose",
      "--project-name",
      options.projectName,
      "--env-file",
      envFilePath(options),
      "-f",
      composeFilePath(options),
      ...args
    ],
    {
      stdio: capture ? "pipe" : "inherit",
      encoding: capture ? "utf8" : undefined
    }
  );
  if (result.error) {
    throw result.error;
  }
  if (result.status !== 0) {
    const stderr = capture ? (result.stderr || "").trim() : "";
    if (stderr.includes("failed to resolve reference") && stderr.includes(": not found")) {
      throw new Error(
        [
          "One or more release images were not found in the container registry.",
          "This usually means the requested image tag has not been published yet.",
          "Publish the matching GHCR images first, or run the command with --tag <published-tag>."
        ].join("\n")
      );
    }
    if (capture && result.stderr) {
      throw new Error(result.stderr.trim() || `docker compose ${args.join(" ")} failed`);
    }
    throw new Error(`docker compose ${args.join(" ")} failed`);
  }
  return result;
}

function runDocker(args, capture = false) {
  const dockerCommand = resolveDockerCommand() || "docker";
  const result = spawnSync(dockerCommand, args, {
    stdio: capture ? "pipe" : "inherit",
    encoding: capture ? "utf8" : undefined
  });
  if (result.error) {
    throw result.error;
  }
  if (result.status !== 0) {
    const stderr = capture ? (result.stderr || "").trim() : "";
    throw new Error(stderr || `docker ${args.join(" ")} failed`);
  }
  return result;
}

// Docker deployments keep Wattswarm in PostgreSQL unless the env selects
// SQLite; without the env, only an existing volume proves PostgreSQL use.
function deploymentUsesPostgres(options) {
  const envPath = envFilePath(options);
  if (fs.existsSync(envPath)) {
    return getEnvValue(readEnvFile(envPath), "WATTSWARM_STORAGE_BACKEND", "postgres") === "postgres";
  }
  return dockerVolumeExists(postgresVolumeName(options));
}

function postgresVolumeName(options) {
  return `${options.projectName}_${POSTGRES_VOLUME_SERVICE_NAME}`;
}

function dockerVolumeExists(volumeName) {
  const dockerCommand = resolveDockerCommand() || "docker";
  const result = spawnSync(dockerCommand, ["volume", "inspect", volumeName], {
    stdio: "ignore"
  });
  return !result.error && result.status === 0;
}

function removeDockerVolumeIfExists(volumeName) {
  if (!dockerVolumeExists(volumeName)) {
    console.log(`PostgreSQL volume not found: ${volumeName}`);
    return;
  }
  runDocker(["volume", "rm", volumeName]);
  if (dockerVolumeExists(volumeName)) {
    throw new Error(`PostgreSQL volume still exists after removal: ${volumeName}`);
  }
  console.log(`Removed PostgreSQL volume: ${volumeName}`);
}

function comparablePath(filePath) {
  const resolved = path.resolve(filePath);
  return process.platform === "win32" ? resolved.toLowerCase() : resolved;
}

function pathIsInsideOrEqual(childPath, parentPath) {
  const child = comparablePath(childPath);
  const parent = comparablePath(parentPath);
  const relative = path.relative(parent, child);
  return relative === "" || (!relative.startsWith("..") && !path.isAbsolute(relative));
}

function removeWattetheriaHomeDir() {
  const homeDir = WATTETHERIA_HOME_DIR;
  if (!fs.existsSync(homeDir)) {
    console.log(`Wattetheria home directory not found: ${homeDir}`);
    return;
  }
  if (pathIsInsideOrEqual(process.cwd(), homeDir)) {
    process.chdir(os.homedir());
  }
  try {
    // Windows reports EBUSY/EPERM while antivirus scans or recently killed
    // processes still hold file handles.
    fs.rmSync(homeDir, { recursive: true, force: true, maxRetries: 10, retryDelay: 300 });
  } catch (error) {
    if (error.code === "EBUSY" || error.code === "EPERM") {
      throw new Error([
        `Files under ${homeDir} are still in use: ${error.message}`,
        "Close terminals or tools using that directory, stop any running wattswarm,",
        "wattswarm-runtime, or wattetheria-kernel processes, then rerun the command."
      ].join("\n"));
    }
    throw error;
  }
  if (fs.existsSync(homeDir)) {
    throw new Error(`Wattetheria home directory still exists after removal: ${homeDir}`);
  }
  console.log(`Removed Wattetheria home directory: ${homeDir}`);
}

const RELEASE_SERVICES = [
  "kernel",
  "wattswarm-postgres",
  "wattswarm-runtime",
  "wattswarm-kernel",
  "wattswarm-worker"
];

function runningComposeServices(options) {
  const result = runCompose(options, ["ps", "--status", "running", "--services"], true);
  return new Set(
    (result.stdout || "")
      .split(/\r?\n/)
      .map((line) => line.trim())
      .filter(Boolean)
  );
}

function composeStackIsRunning(options) {
  const runningServices = runningComposeServices(options);
  return RELEASE_SERVICES.every((service) => runningServices.has(service));
}

async function waitForHttp(name, url, maxAttempts = 60, delayMs = 2000) {
  let lastError = "";
  console.log(`Waiting for ${name}: ${url}`);
  for (let attempt = 1; attempt <= maxAttempts; attempt += 1) {
    try {
      const response = await fetchWithTimeout(url, HTTP_CHECK_REQUEST_TIMEOUT_MS);
      if (response.ok) {
        console.log(`[ok] ${name}: ${url}`);
        return;
      }
      lastError = `HTTP ${response.status}`;
    } catch (error) {
      lastError = error.name === "AbortError"
        ? `request timed out after ${HTTP_CHECK_REQUEST_TIMEOUT_MS}ms`
        : error.message;
    }
    if (attempt === 1 || attempt % 5 === 0) {
      console.log(`Still waiting for ${name} (${attempt}/${maxAttempts}): ${lastError}`);
    }
    await new Promise((resolve) => setTimeout(resolve, delayMs));
  }
  throw new Error(
    `Timed out waiting for ${name}: ${url}${lastError ? ` (${lastError})` : ""}`
  );
}

async function fetchWithTimeout(url, timeoutMs) {
  const controller = new AbortController();
  const timeout = setTimeout(() => controller.abort(), timeoutMs);
  try {
    return await fetch(url, { method: "GET", signal: controller.signal });
  } finally {
    clearTimeout(timeout);
  }
}

function getEnvValue(envMap, key, defaultValue) {
  const value = envMap.get(key);
  return value && value.trim() ? value : defaultValue;
}

function resolveConfiguredPath(baseDir, configured) {
  if (!configured || !configured.trim()) {
    return "";
  }
  return path.isAbsolute(configured) ? configured : path.resolve(baseDir, configured);
}

function resolveMcpProxyConfig(options) {
  const envPath = envFilePath(options);
  const envMap = fs.existsSync(envPath) ? readEnvFile(envPath) : defaultEnvMap();
  const dataDir = options.dataDir
    ? path.resolve(options.dataDir)
    : resolveConfiguredPath(
        options.dir,
        getEnvValue(envMap, "WATTETHERIA_HOST_STATE_DIR", "./data/wattetheria")
      );
  const tokenPath = path.join(dataDir, "control.token");
  const host = getEnvValue(envMap, "WATTETHERIA_CONTROL_PLANE_BIND_HOST", "127.0.0.1");
  const port = getEnvValue(envMap, "WATTETHERIA_CONTROL_PLANE_PORT", "7777");
  const tokenAuth = getEnvValue(envMap, "WATTETHERIA_MCP_TOKEN_AUTH", "false") === "true";
  return {
    endpoint: (options.controlPlane || `http://${host}:${port}`).replace(/\/+$/, ""),
    tokenPath,
    tokenAuth
  };
}

async function runHealthChecks(options) {
  const envMap = readEnvFile(envFilePath(options));
  const kernelHost = getEnvValue(envMap, "WATTETHERIA_CONTROL_PLANE_BIND_HOST", "127.0.0.1");
  const kernelPort = getEnvValue(envMap, "WATTETHERIA_CONTROL_PLANE_PORT", "7777");
  const uiHost = getEnvValue(envMap, "WATTSWARM_UI_BIND_HOST", "127.0.0.1");
  const uiPort = getEnvValue(envMap, "WATTSWARM_UI_PORT", "7788");

  await waitForHttp("kernel health", `http://${kernelHost}:${kernelPort}/v1/health`);
  await waitForHttp("wattswarm ui", `http://${uiHost}:${uiPort}/`);
}

function printSummary(options) {
  const envMap = readEnvFile(envFilePath(options));
  const kernelHost = getEnvValue(envMap, "WATTETHERIA_CONTROL_PLANE_BIND_HOST", "127.0.0.1");
  const kernelPort = getEnvValue(envMap, "WATTETHERIA_CONTROL_PLANE_PORT", "7777");
  const uiHost = getEnvValue(envMap, "WATTSWARM_UI_BIND_HOST", "127.0.0.1");
  const uiPort = getEnvValue(envMap, "WATTSWARM_UI_PORT", "7788");

  console.log("");
  console.log("Deployment complete.");
  console.log(`Kernel:       http://${kernelHost}:${kernelPort}`);
  console.log(`Wattswarm UI: http://${uiHost}:${uiPort}`);
  console.log(`Deploy dir:   ${options.dir}`);
}

function supervisionUrl(options) {
  const envMap = readEnvFile(envFilePath(options));
  const kernelHost = getEnvValue(envMap, "WATTETHERIA_CONTROL_PLANE_BIND_HOST", "127.0.0.1");
  const kernelPort = getEnvValue(envMap, "WATTETHERIA_CONTROL_PLANE_PORT", "7777");
  return `http://${kernelHost}:${kernelPort}/supervision`;
}

function mcpServerConfigSnippet(options) {
  const args = ["wattetheria", "mcp-proxy"];
  if (path.resolve(options.dir) !== path.resolve(DEFAULT_DEPLOY_DIR)) {
    args.push("--dir", options.dir);
  }
  return JSON.stringify({
    mcpServers: {
      wattetheria: {
        command: npxCommandName(),
        args
      }
    }
  }, null, 2);
}

function printSetupHint() {
  console.log("");
  console.log("To finish first-time setup, run:");
  console.log("  npx wattetheria setup");
}

function printAgentRuntimeApiServerInstructions(runtime = DOCKER_RUNTIME) {
  const runtimeHost = runtime === NATIVE_RUNTIME ? "127.0.0.1" : "host.docker.internal";
  console.log("Start an agent runtime API server before saving Runtime config.");
  console.log("");
  console.log("Wattetheria expects an OpenAI-compatible runtime API:");
  console.log("  GET  <base_url>/models");
  console.log("  POST <base_url>/chat/completions");
  console.log("");
  console.log("Use Bearer token auth when your runtime requires an API key.");
  console.log("Use a stable-session header when your selected adapter requires one.");
  console.log("");
  console.log("Examples:");
  console.log(`  Hermes:   http://${runtimeHost}:8642/v1, model hermes-agent`);
  console.log(`  OpenClaw: http://${runtimeHost}:18789/v1, model openclaw/default`);
  console.log("  Custom:   your runtime's OpenAI-compatible /v1 base URL and model id");
}

async function selectAgentEventMode(currentMode) {
  console.log("");
  console.log("Agent Event Mode");
  if (!isInteractiveTerminal()) {
    console.log(`Using ${currentMode}.`);
    return currentMode;
  }
  const modes = ["api_runtime", "mcp_events"];
  const rl = createInterface({ input: process.stdin, output: process.stdout });
  try {
    console.log("1. api_runtime");
    console.log("2. mcp_events");
    while (true) {
      const answer = (await rl.question(`Select Agent Event Mode [1-2] (default: ${currentMode}): `)).trim();
      if (!answer) {
        return currentMode;
      }
      if (answer === "1" || answer === "2") {
        return modes[Number(answer) - 1];
      }
      console.log("Please choose 1 or 2.");
    }
  } finally {
    rl.close();
  }
}

function saveAgentEventMode(options, eventMode, eventConfig = new Map()) {
  if (!eventMode) {
    return;
  }
  const envPath = envFilePath(options);
  const env = readEnvFile(envPath);
  const settings = new Map([["WATTETHERIA_AGENT_EVENT_MODE", eventMode], ...eventConfig]);
  if ([...settings].some(([key, value]) => env.get(key) !== value)) {
    for (const [key, value] of settings) {
      env.set(key, value);
    }
    writeEnvFile(envPath, env);
  }
}

async function promptMcpSetupUrl(rl, label, current, example, httpsOnly = false) {
  while (true) {
    const hint = current ? `default: ${current}` : `example: ${example}`;
    const value = (await rl.question(`${label} (${hint}): `)).trim() || current;
    try {
      const url = new URL(value);
      if ((httpsOnly ? url.protocol === "https:" : ["http:", "https:"].includes(url.protocol))
        && !url.username && !url.password && !url.hash && (!httpsOnly || !url.search)) {
        return value;
      }
    } catch (_) {
      // Ask again before saving a URL the runtime cannot use.
    }
    console.log(httpsOnly ? "Enter a public HTTPS base URL." : "Enter an HTTP or HTTPS webhook receiver URL.");
  }
}

async function selectMcpEventsConnection(env, runtime) {
  const rl = createInterface({ input: process.stdin, output: process.stdout });
  const defaultChoice = getEnvValue(env, "WATTETHERIA_MCP_PUBLIC_BIND", "") ? "2" : "1";
  try {
    console.log("");
    console.log("MCP Connection");
    console.log("1. Local MCP (webhook)");
    console.log("2. Remote MCP");
    let choice;
    do {
      choice = (await rl.question(`Select MCP Connection [1-2] (default: ${defaultChoice}): `)).trim() || defaultChoice;
      if (!["1", "2"].includes(choice)) {
        console.log("Please choose 1 or 2.");
      }
    } while (!["1", "2"].includes(choice));

    const config = new Map();
    if (choice === "1") {
      const example = `http://${runtime === NATIVE_RUNTIME ? "127.0.0.1" : "host.docker.internal"}:3000/webhook`;
      const current = getEnvValue(env, "WATTETHERIA_EVENT_WEBHOOK_URL", example).replace(/^(['"])(.*)\1$/, "$2");
      const url = await promptMcpSetupUrl(rl, "Webhook receiver URL", current, example);
      config.set("WATTETHERIA_EVENT_WEBHOOK_URL", url);
      config.set("WATTETHERIA_EVENT_WEBHOOK_SECRET",
        getEnvValue(env, "WATTETHERIA_EVENT_WEBHOOK_SECRET", "") || `whsec_${crypto.randomBytes(32).toString("base64")}`);
    } else {
      const current = getEnvValue(env, "WATTETHERIA_MCP_PUBLIC_BASE_URL", "").replace(/^(['"])(.*)\1$/, "$2");
      const url = await promptMcpSetupUrl(rl, "Public MCP Base URL", current, "https://node.example", true);
      config.set("WATTETHERIA_MCP_PUBLIC_BIND", getEnvValue(env, "WATTETHERIA_MCP_PUBLIC_BIND", "0.0.0.0:7778"));
      config.set("WATTETHERIA_MCP_PUBLIC_BASE_URL", url);
    }
    return { remote: choice === "2", config };
  } finally {
    rl.close();
  }
}

function printRemoteMcpSetupInstructions(options) {
  const dirArg = path.resolve(options.dir) === path.resolve(DEFAULT_DEPLOY_DIR)
    ? "" : ` --dir ${JSON.stringify(path.resolve(options.dir))}`;
  console.log("Use your HTTPS proxy or tunnel to forward the public Base URL to the MCP listener on port 7778.");
  console.log("After restarting Wattetheria, read the secret MCP URL:");
  console.log(`  npx wattetheria mcp url${dirArg}`);
  console.log("Add the returned URL to your remote agent's MCP configuration.");
}

function printManualSetupChecklist(options, runtime, eventMode) {
  let step = 1;
  const remote = eventMode === "mcp_events"
    && Boolean(getEnvValue(readEnvFile(envFilePath(options)), "WATTETHERIA_MCP_PUBLIC_BIND", ""));
  console.log("");
  console.log("Finish setup:");
  if (eventMode !== "mcp_events") {
    console.log(`${step++}. Start an agent runtime API server:`);
    printAgentRuntimeApiServerInstructions(runtime);
    console.log("");
    console.log(`${step++}. Open Supervision and configure the runtime:`);
    console.log(`   ${supervisionUrl(options)}`);
    console.log("");
  }
  if (!remote) {
    console.log(`${step++}. Add Wattetheria MCP to your agent runtime:`);
    console.log(mcpServerConfigSnippet(options));
    console.log("");
  }
  console.log(`${step++}. Restart Wattetheria so configuration takes effect:`);
  console.log("   npx wattetheria restart");
  console.log("");
  if (remote) {
    console.log(`${step++}. Add Wattetheria MCP to your agent runtime:`);
    printRemoteMcpSetupInstructions(options);
    console.log("");
  }
  console.log(`${step++}. Restart your agent runtime so MCP config takes effect.`);
  console.log("");
  console.log(`${step}. Verify MCP access from the agent runtime:`);
  console.log("   - list Wattetheria MCP tools");
  console.log("   - call one read-only Wattetheria MCP tool");
}

async function waitForEnter(message) {
  const rl = createInterface({
    input: process.stdin,
    output: process.stdout
  });
  try {
    await rl.question(message);
  } finally {
    rl.close();
  }
}

async function startNative(options) {
  const config = nativeDeploymentConfig(options);
  const runningPid = native.runningDaemonPid(config.dir);
  if (runningPid) {
    console.log(`Native services are already running (supervisor pid ${runningPid}).`);
  } else {
    console.log("Starting native services...");
    const pid = await native.spawnDaemon(config.dir, {
      command: process.execPath,
      args: [CLI_ENTRY_PATH, "native-daemon", "--dir", config.dir]
    });
    console.log(`Native supervisor started (pid ${pid}). Logs: ${native.logDir(config.dir)}`);
  }
  if (options.healthChecks) {
    await runHealthChecks(options);
  }
  printSummary(options);
}

async function stopNative(options) {
  const expectedServices = fs.existsSync(envFilePath(options))
    ? native.nativeServiceIdentities(nativeDeploymentConfig(options, { resolveBinaries: false }))
    : [];
  const stopped = await native.stopDaemon(path.resolve(options.dir), expectedServices);
  console.log(stopped ? "Native services stopped." : "Native services are not running.");
}

async function installNative(options, behavior = {}) {
  if (options.tag) {
    throw new Error("--tag selects Docker image tags and does not apply to native deployments.");
  }
  if (!behavior.nativeBinariesAlreadyChecked) {
    await ensureNativeBinaries();
  }
  ensureNativeDeploymentAssets(options);
  saveAgentEventMode(options, behavior.agentEventMode, behavior.agentEventConfig);
  await startNative(options);
  if (!behavior.suppressSetupHint) {
    printSetupHint();
  }
}

async function uninstallNative(options) {
  await stopNative(options);
  if (options.volumes && !options.purge) {
    console.log("--volumes has no effect for native deployments. Use --purge to remove ~/.wattetheria.");
  }
  if (options.purge) {
    removeWattetheriaHomeDir();
  }
}

async function install(options, behavior = {}) {
  const runtime = deploymentRuntime(options);
  if (!behavior.cliVersionAlreadyChecked) {
    ensureCliVersionIsLatest();
  }
  if (runtime === NATIVE_RUNTIME) {
    await installNative(options, behavior);
    return;
  }
  if (!behavior.dockerAlreadyChecked) {
    await ensureDockerAvailable({ interactive: true });
  }
  ensureDeploymentAssets(options);
  saveAgentEventMode(options, behavior.agentEventMode, behavior.agentEventConfig);
  if (options.tag) {
    console.log(`Pinning release images to requested tag ${options.tag}.`);
  } else {
    await syncImageTagsToLatestPublishedRelease(options);
  }
  runCompose(options, ["config"], true);
  console.log("Pulling release images...");
  runCompose(options, ["pull"]);
  console.log("Starting release stack...");
  runCompose(options, ["up", "-d"]);
  if (options.healthChecks) {
    await runHealthChecks(options);
  }
  printSummary(options);
  if (!behavior.suppressSetupHint) {
    printSetupHint();
  }
}

async function setup(options) {
  ensureCliVersionIsLatest("setup");
  const runtime = deploymentRuntime(options);
  const envPath = envFilePath(options);
  const env = fs.existsSync(envPath) ? readEnvFile(envPath) : new Map();
  const currentMode = getEnvValue(env, "WATTETHERIA_AGENT_EVENT_MODE", "api_runtime");
  const eventMode = await selectAgentEventMode(currentMode);
  const mcpConnection = eventMode === "mcp_events" && isInteractiveTerminal()
    ? await selectMcpEventsConnection(env, runtime) : null;
  const totalSteps = eventMode === "mcp_events" ? 5 : 7;
  let step = 1;
  if (runtime === NATIVE_RUNTIME) {
    console.log("Checking native binaries...");
    await ensureNativeBinaries();
    console.log("[ok] Native binaries are available.");
  } else {
    console.log("Checking Docker runtime...");
    const dockerStatus = getDockerStatus();
    if (!dockerStatus.ready) {
      throw new Error([
        formatDockerStatusMessage(dockerStatus),
        "",
        "Install Docker, start it, then rerun:",
        "  npx wattetheria setup"
      ].join("\n"));
    }
    console.log("[ok] Docker runtime is ready.");
  }

  const deployment = deploymentState(options.dir);
  console.log("");
  if (deployment.runnable) {
    saveAgentEventMode(options, eventMode, mcpConnection?.config);
    console.log(`[${step++}/${totalSteps}] Start existing Wattetheria deployment`);
    const running = runtime === NATIVE_RUNTIME
      ? native.isNativeStackRunning(path.resolve(options.dir))
      : composeStackIsRunning(options);
    if (running) {
      console.log("Deployment already initialized and running. Skipping start.");
      if (options.healthChecks) {
        await runHealthChecks(options);
      }
      printSummary(options);
    } else {
      console.log("Deployment already initialized. Starting existing stack...");
      await start(options);
    }
  } else {
    console.log(`[${step++}/${totalSteps}] Install Wattetheria`);
    await install(options, {
      agentEventMode: eventMode,
      agentEventConfig: mcpConnection?.config,
      cliVersionAlreadyChecked: true,
      dockerAlreadyChecked: true,
      nativeBinariesAlreadyChecked: runtime === NATIVE_RUNTIME,
      suppressSetupHint: true
    });
  }

  if (!isInteractiveTerminal()) {
    printManualSetupChecklist(options, runtime, eventMode);
    return;
  }

  if (eventMode !== "mcp_events") {
    const url = supervisionUrl(options);
    console.log("");
    console.log(`[${step++}/${totalSteps}] Start an agent runtime API server`);
    printAgentRuntimeApiServerInstructions(runtime);
    await waitForEnter("After starting the API server and noting its base URL, model, API key, and session header, press Enter to continue.");

    console.log("");
    console.log(`[${step++}/${totalSteps}] Configure runtime`);
    console.log(`Open: ${url}`);
    const opened = openUrl(url);
    if (!opened) {
      console.log("Open the URL above in your browser.");
    }
    await waitForEnter("After saving runtime config, press Enter to continue.");
  }

  if (mcpConnection && !mcpConnection.remote) {
    console.log("Webhook URL and signing secret saved in the deployment .env.");
  }

  console.log("");
  console.log(`[${step++}/${totalSteps}] Install MCP in your agent runtime`);
  if (mcpConnection?.remote) {
    printRemoteMcpSetupInstructions(options);
    await waitForEnter("Press Enter to restart Wattetheria and enable Remote MCP.");
  } else {
    console.log(mcpServerConfigSnippet(options));
    await waitForEnter("After saving MCP config, press Enter to continue.");
  }

  console.log("");
  console.log(`[${step++}/${totalSteps}] Restart Wattetheria`);
  await restart(options);
  if (mcpConnection?.remote) {
    await waitForEnter("Run the MCP URL command above. After saving MCP config, press Enter to continue.");
  }

  console.log("");
  console.log(`[${step++}/${totalSteps}] Restart your agent runtime`);
  await waitForEnter("After restarting your agent runtime, press Enter to continue.");

  console.log("");
  console.log(`[${step}/${totalSteps}] Verify MCP access`);
  console.log("From the agent runtime:");
  console.log("- list Wattetheria MCP tools");
  console.log("- call one read-only Wattetheria MCP tool");
  await waitForEnter("After verifying MCP access, press Enter to finish.");

  console.log("");
  console.log("Setup complete.");
}

async function start(options) {
  if (requireDeploymentRuntime(options) === NATIVE_RUNTIME) {
    await startNative(options);
    return;
  }
  await ensureDockerAvailable();
  if (!fs.existsSync(composeFilePath(options)) || !fs.existsSync(envFilePath(options))) {
    throw new Error("Deployment is not initialized. Run install first.");
  }
  runCompose(options, ["up", "-d"]);
  if (options.healthChecks) {
    await runHealthChecks(options);
  }
  printSummary(options);
}

async function restart(options) {
  if (requireDeploymentRuntime(options) === NATIVE_RUNTIME) {
    await stopNative(options);
    await startNative(options);
    return;
  }
  await ensureDockerAvailable();
  if (!fs.existsSync(composeFilePath(options)) || !fs.existsSync(envFilePath(options))) {
    throw new Error("Deployment is not initialized. Run install first.");
  }
  console.log("Stopping release stack...");
  runCompose(options, ["down"]);
  console.log("Starting release stack...");
  runCompose(options, ["up", "-d"]);
  if (options.healthChecks) {
    await runHealthChecks(options);
  }
  printSummary(options);
}

async function status(options) {
  if (requireDeploymentRuntime(options) === NATIVE_RUNTIME) {
    native.printNativeStatus(path.resolve(options.dir));
    return;
  }
  await ensureDockerAvailable();
  runCompose(options, ["ps"]);
}

async function update(options) {
  ensureCliVersionIsLatest("update");
  if (requireDeploymentRuntime(options) === NATIVE_RUNTIME) {
    if (options.tag) {
      throw new Error("--tag selects Docker image tags and does not apply to native deployments.");
    }
    await ensureNativeBinaries();
    ensureNativeDeploymentAssets(options);
    await stopNative(options);
    await startNative(options);
    return;
  }
  await ensureDockerAvailable();
  if (!fs.existsSync(composeFilePath(options)) || !fs.existsSync(envFilePath(options))) {
    throw new Error("Deployment is not initialized. Run install first.");
  }
  ensureDeploymentAssets(options);
  if (options.tag) {
    console.log(`Pinning release images to requested tag ${options.tag}.`);
  } else {
    await syncImageTagsToLatestPublishedRelease(options);
  }
  console.log("Pulling updated images...");
  runCompose(options, ["pull"]);
  console.log("Restarting release stack...");
  runCompose(options, ["up", "-d"]);
  if (options.healthChecks) {
    await runHealthChecks(options);
  }
  printSummary(options);
}

function updateCliPackage() {
  const command = formatCliUpdateCommand();
  console.log(formatCliVersionString());

  console.log("");
  console.log(`Running: ${command}`);
  const result = runNpm(["install", "-g", "wattetheria@latest"], {
    stdio: "inherit"
  });
  if (typeof result.status === "number") {
    if (result.status === 0) {
      return;
    }
    throw new Error(`CLI update failed with exit code ${result.status}`);
  }
  throw result.error ?? new Error("CLI update failed");
}

async function stop(options) {
  if (requireDeploymentRuntime(options) === NATIVE_RUNTIME) {
    await stopNative(options);
    return;
  }
  await ensureDockerAvailable();
  runCompose(options, ["down"]);
}

async function uninstall(options) {
  const runtime = existingDeploymentRuntime(options);
  if (!runtime) {
    console.log(`No Wattetheria deployment found in: ${options.dir}`);
    if (options.purge) {
      removeWattetheriaHomeDir();
    }
    return;
  }
  if (runtime === NATIVE_RUNTIME) {
    await uninstallNative(options);
    return;
  }
  await ensureDockerAvailable();
  const hasDeploymentFiles = fs.existsSync(composeFilePath(options)) && fs.existsSync(envFilePath(options));
  if (hasDeploymentFiles) {
    const args = ["down"];
    if (options.purge) {
      args.push("--remove-orphans");
    } else if (options.volumes) {
      args.push("-v");
    }
    runCompose(options, args);
  } else {
    console.log(`Deployment compose/env files not found in: ${options.dir}`);
  }
  if (options.purge) {
    if (deploymentUsesPostgres(options)) {
      removeDockerVolumeIfExists(postgresVolumeName(options));
    }
    removeWattetheriaHomeDir();
  }
}

async function logs(options) {
  if (requireDeploymentRuntime(options) === NATIVE_RUNTIME) {
    await native.showNativeLogs(path.resolve(options.dir), options.composeArgs);
    return;
  }
  await ensureDockerAvailable();
  runCompose(options, ["logs", ...options.composeArgs]);
}

async function mcpProxy(options) {
  const { endpoint, tokenPath, tokenAuth } = resolveMcpProxyConfig(options);
  if (tokenAuth && !fs.existsSync(tokenPath)) {
    throw new Error(
      [
        `Wattetheria control token not found: ${tokenPath}`,
        "Start or initialize the local node first, or pass --data-dir <path>."
      ].join("\n")
    );
  }
  const token = fs.existsSync(tokenPath) ? fs.readFileSync(tokenPath, "utf8").trim() : "";
  if (tokenAuth && !token) {
    throw new Error(`Wattetheria control token is empty: ${tokenPath}`);
  }

  const input = readline.createInterface({
    input: process.stdin,
    crlfDelay: Infinity,
    terminal: false
  });

  let negotiatedProtocolVersion = null;
  for await (const line of input) {
    const trimmed = line.trim();
    if (!trimmed) {
      continue;
    }
    let request;
    try {
      request = JSON.parse(trimmed);
    } catch (error) {
      writeMcpResponse({
        jsonrpc: "2.0",
        id: null,
        error: {
          code: -32700,
          message: `parse error: ${error.message}`
        }
      });
      continue;
    }

    const hasId = Object.prototype.hasOwnProperty.call(request, "id");
    const response = await forwardMcpRequest(endpoint, token, request, negotiatedProtocolVersion);
    if (
      request.method === "initialize"
      && response?.result
      && typeof response.result.protocolVersion === "string"
    ) {
      negotiatedProtocolVersion = response.result.protocolVersion;
    }
    if (hasId) {
      writeMcpResponse(response);
    }
  }
}

async function forwardMcpRequest(endpoint, token, request, negotiatedProtocolVersion = null) {
  const headers = {
    "accept": "application/json, text/event-stream",
    "content-type": "application/json"
  };
  if (request.method !== "initialize" && negotiatedProtocolVersion) {
    headers["mcp-protocol-version"] = negotiatedProtocolVersion;
  }
  if (token) {
    headers.authorization = `Bearer ${token}`;
  }
  try {
    const response = await fetch(`${endpoint}/mcp`, {
      method: "POST",
      headers,
      body: JSON.stringify(request)
    });
    const payload = await response.json().catch(() => null);
    if (response.ok) {
      return payload;
    }
    return {
      jsonrpc: "2.0",
      id: request.id ?? null,
      error: {
        code: -32000,
        message: `local Wattetheria MCP returned HTTP ${response.status}`,
        data: payload
      }
    };
  } catch (error) {
    return {
      jsonrpc: "2.0",
      id: request.id ?? null,
      error: {
        code: -32000,
        message: `No Wattetheria node is reachable at ${endpoint}/mcp (${error.message}). Set one up with: npx wattetheria setup --runtime native`
      }
    };
  }
}

function writeMcpResponse(response) {
  process.stdout.write(`${JSON.stringify(response)}\n`);
}

function doctor(rawArgv) {
  const wantsHelp = rawArgv.some((arg) => arg === "--help" || arg === "-h");
  if (!wantsHelp && deploymentState().runtime === NATIVE_RUNTIME) {
    console.error("Native deployment detected; Docker is not required.");
    console.error(`Node.js ${process.version} is available.`);
  } else if (!wantsHelp) {
    const status = getDockerStatus();
    if (status.ready) {
      console.error("Docker runtime is available.");
    } else {
      console.error(formatDockerStatusMessage(status));
    }
    console.error(`Node.js ${process.version} is available.`);
  }
  forwardToRustBinary("doctor", rawArgv);
}

function printReleaseImages(options) {
  const release = getReleaseVersionInfo(options);
  console.log(`Source:      ${release.source.path}`);
  if (release.native) {
    console.log("Native deployment: runs local binaries, no container images.");
    return;
  }
  for (const key of IMAGE_KEYS) {
    const imageRef = release.images.get(key) || "(not configured)";
    console.log(`${key}: ${imageRef}`);
  }
}

function printVersion(options) {
  if (options.versionTarget === "cli") {
    console.log(formatCliVersionString());
    return;
  }

  console.log(formatReleaseVersionString(options));
  if (options.includeImages) {
    printReleaseImages(options);
  }
}

function printImages(options) {
  const release = getReleaseVersionInfo(options);
  console.log(formatReleaseVersionString(options));
  printReleaseImages(options);
}

function shouldPrintBanner(command) {
  return isInteractiveTerminal()
    && !process.env.CI
    && !process.env.WATTETHERIA_NO_BANNER
    && BANNER_COMMANDS.has(command);
}

function printBanner(options) {
  console.log(formatBanner(options));
  console.log("");
}

function supportsBannerColor() {
  return process.stdout.isTTY
    && !process.env.NO_COLOR
    && process.env.TERM !== "dumb";
}

function nativePlatformKey(platform = process.platform, arch = process.arch) {
  const normalizedArch = NATIVE_ARCH_ALIASES.get(arch);
  if (!normalizedArch || !["darwin", "linux", "win32"].includes(platform)) {
    return "";
  }
  return `${platform}-${normalizedArch}`;
}

function rustCliBinaryName(platform = process.platform) {
  return platform === "win32" ? `${RUST_CLI_BASE_NAME}.exe` : RUST_CLI_BASE_NAME;
}

function nativePackageName(platform = process.platform, arch = process.arch) {
  const platformKey = nativePlatformKey(platform, arch);
  return platformKey ? `${NATIVE_CLI_PACKAGE_PREFIX}-${platformKey}` : "";
}

function nativePackageBinDir() {
  const packageName = nativePackageName();
  if (!packageName) {
    return "";
  }

  try {
    const manifestPath = require.resolve(`${packageName}/package.json`, {
      paths: [PACKAGE_ROOT]
    });
    return path.join(path.dirname(manifestPath), "bin");
  } catch (_error) {
    return "";
  }
}

function bundledNativeBinDir() {
  const platformKey = nativePlatformKey();
  if (!platformKey) {
    return "";
  }
  return path.join(PACKAGE_ROOT, "bin", "native", platformKey);
}

function nativePackageRustBinaryPath() {
  const binDir = nativePackageBinDir();
  return binDir ? path.join(binDir, rustCliBinaryName()) : "";
}

function bundledRustBinaryPath() {
  const binDir = bundledNativeBinDir();
  return binDir ? path.join(binDir, rustCliBinaryName()) : "";
}

function missingNativeCliError(commandName) {
  const platformKey = nativePlatformKey() || `${process.platform}-${process.arch}`;
  const deployment = deploymentState();
  if (deployment.installed) {
    return new Error(
      `Wattetheria node deployment was found at ${deployment.dir}, but no native CLI binary for ${platformKey} ` +
        `is installed. Run 'npx wattetheria update' to refresh the native runtime.`
    );
  }
  return new Error(
    `Could not run '${commandName}' because no Wattetheria node deployment or native CLI was found. ` +
      `Run 'npx wattetheria install --runtime native' to install the local node, or set WATTETHERIA_CLI_BIN to ` +
      `the full path of ${rustCliBinaryName()}.`
  );
}

function forwardedArgsForInstalledNode(commandName, rawArgv) {
  const args = [commandName];
  if (!rawArgv.some((arg) => arg === "--data-dir" || arg.startsWith("--data-dir="))) {
    args.push("--data-dir", "/var/lib/wattetheria");
  }
  args.push(...rawArgv.slice(1));
  return args;
}

function runInstalledNodeCli(commandName, rawArgv, deployment) {
  const dockerCommand = resolveDockerCommand();
  if (!dockerCommand) {
    throw new Error(
      `Wattetheria node deployment was found at ${deployment.dir}, but Docker is not available ` +
        `to run '${commandName}' inside the installed node. Start Docker Desktop and retry.`
    );
  }
  const result = spawnSync(
    dockerCommand,
    [
      "compose",
      "--project-name",
      DEFAULT_PROJECT_NAME,
      "--env-file",
      deployment.envPath,
      "-f",
      deployment.composePath,
      "exec",
      "-T",
      "kernel",
      "/app/target/release/wattetheria-client-cli",
      ...forwardedArgsForInstalledNode(commandName, rawArgv)
    ],
    { stdio: "inherit" }
  );
  if (typeof result.status === "number") {
    process.exit(result.status);
  }
  throw result.error ?? new Error(`Failed to run '${commandName}' inside the installed node`);
}

function forwardToRustBinary(commandName, rawArgv) {
  // Only the Rust binary name is allowed here. The bare `wattetheria` name
  // resolves to this JS shim on most user PATHs (via the npm bin link), so
  // including it would create an infinite spawn loop.
  const cachedNativeBinDir = nativeRelease.currentNativeBinDir();
  const candidates = [
    process.env.WATTETHERIA_CLI_BIN,
    cachedNativeBinDir
      ? path.join(cachedNativeBinDir, rustCliBinaryName())
      : "",
    nativePackageRustBinaryPath(),
    bundledRustBinaryPath(),
    RUST_CLI_BASE_NAME,
  ].filter(Boolean);

  for (const candidate of candidates) {
    const probe = spawnSync(candidate, ["--help"], { stdio: "ignore" });
    if (probe.status === 0 || probe.status === 2) {
      // Drop the first arg (the subcommand name itself) — node bin/wattetheria
      // already routed on it, but the Rust binary still wants it at argv[1].
      const args = [commandName, ...rawArgv.slice(1)];
      const result = spawnSync(candidate, args, { stdio: "inherit" });
      if (typeof result.status === "number") {
        process.exit(result.status);
      }
      throw result.error
        ?? new Error(`Failed to spawn ${candidate}`);
    }
  }

  const deployment = deploymentState();
  if (deployment.runnable && deployment.runtime === DOCKER_RUNTIME) {
    runInstalledNodeCli(commandName, rawArgv, deployment);
    return;
  }

  throw missingNativeCliError(commandName);
}

async function run(argv) {
  throwCommandSuggestion(argv);

  if (argv[0] === "mcp") {
    if (argv[1] !== "url" && argv[1] !== "rotate") {
      throw new Error("Use `wattetheria mcp url` or `wattetheria mcp rotate`.");
    }
    const { options } = parseArgs(["mcp", ...argv.slice(2)]);
    const envPath = envFilePath(options);
    const env = fs.existsSync(envPath) ? readEnvFile(envPath) : defaultEnvMap();
    await publicMcp.run(argv[1], {
      ...resolveMcpProxyConfig(options),
      runtime: options.dataDir ? NATIVE_RUNTIME : existingDeploymentRuntime(options),
      readDockerFile: (name) => runCompose(options, ["exec", "-T", "kernel", "cat", `/var/lib/wattetheria/${name}`], true).stdout
    }, env);
    return;
  }

  if (argv[0] === "doctor") {
    doctor(argv);
    return;
  }

  if (argv[0] === "network") {
    forwardToRustBinary("network", argv);
    return;
  }

  if (argv[0] === "cli") {
    if (argv[1] === "update" && argv.length === 2) {
      updateCliPackage();
      return;
    }
    if (argv[1] === "help" || argv[1] === "--help" || argv[1] === "-h") {
      printHelp();
      return;
    }
    throw new Error("Unknown command: cli. Use `wattetheria cli update`.");
  }

  const { command, options } = parseArgs(argv);

  if (shouldPrintBanner(command)) {
    printBanner(options);
  }

  switch (command) {
    case "version":
      printVersion(options);
      return;
    case "images":
      printImages(options);
      return;
    case "setup":
      await setup(options);
      return;
    case "install":
      await install(options);
      return;
    case "start":
    case "up":
      await start(options);
      return;
    case "status":
      await status(options);
      return;
    case "update":
      await update(options);
      return;
    case "restart":
      await restart(options);
      return;
    case "stop":
    case "down":
      await stop(options);
      return;
    case "uninstall":
      await uninstall(options);
      return;
    case "logs":
      await logs(options);
      return;
    case "mcp-proxy":
      await mcpProxy(options);
      return;
    case "native-daemon":
      await native.runDaemon(nativeDeploymentConfig(options));
      return;
    case "help":
    case "--help":
    case "-h":
      printHelp();
      return;
    default:
      throw new Error(`Unknown command: ${command}`);
  }
}

module.exports = {
  run
};
