// OpenCode calls every function this module exports as a plugin, so it exports only `Muster`.
//
// Tells the Muster daemon that owns this pane what OpenCode is doing: working, waiting on you or
// idle, its model and how full its context is, and the session's id. After each completed tool
// call in the top-level session, it also pulls unread at-work messages from the daemon and appends
// them to the tool's output so the model sees them in the same turn. It mints a delegated
// attachment token (`MUSTER_PANE_TOKEN`) via `"$MUSTER_DAEMON" delegate mint`, passes it to
// `"$MUSTER_DAEMON" report` and shell commands, rotates it on top-level session switches, and does
// nothing outside a Muster pane.
//
// What each event means was measured on OpenCode 1.18.34 (docs/observations/opencode-1.18.34.md,
// section 5): `session.status` busy as a turn starts, `session.idle` as every turn ends, Esc and a
// refused permission included, `permission.asked` and `permission.replied` around a permission
// prompt, and token counts on each assistant message.

import { execFile } from "node:child_process";

// What OpenCode's events have said so far, which decides what the next one means.
function initial() {
  return {
    // Sessions a sub-agent runs in, mapped to their parent session id: their turns start and end
    // inside the main session's, and reporting them would read the pane idle while its agent works.
    children: new Map(),
    permissions: new Set(),
    state: null,
    // The cost of each assistant message, by id, since each is reported as it grows.
    costs: new Map(),
    // The last usage reported: OpenCode updates a message several times with the same counts.
    usage: null,
    // The top-level session the pane shows.
    session: undefined,
    acceptedPromptID: undefined,
  };
}

// The reports one event calls for, each a list of `report`'s arguments; `window` gives a model's
// context window in tokens, when known.
function reports(event, seen, window = () => undefined) {
  const properties = event.properties ?? {};
  const info = properties.info ?? {};
  const session = properties.sessionID ?? info.sessionID ?? info.id;
  if ((event.type === "session.created" || event.type === "session.updated") && info.parentID) {
    seen.children.set(info.id, info.parentID);
  }
  if (session !== undefined && seen.children.has(session)) {
    // A sub-agent's turn is inside the main session's, but its permission prompt holds the whole
    // session up, and what it spends is the session's spend.
    if (event.type === "message.updated") {
      return spend(info, seen);
    }
    if (!event.type.startsWith("permission.")) {
      return [];
    }
  }
  const switched = [];
  if (
    (event.type === "session.status" || event.type === "message.updated") &&
    session !== undefined &&
    seen.session !== undefined &&
    session !== seen.session &&
    !seen.children.has(session)
  ) {
    // Switching to an earlier session publishes no `session.created`: its events say it.
    start(seen, session);
    switched.push(["--agent", "opencode", "--session-id", session]);
  }
  const state = (said) => {
    if (seen.state === said) {
      return [];
    }
    seen.state = said;
    return [["--agent", "opencode", "--state", said]];
  };
  return [...switched, ...said(event, seen, state, window)];
}

// The session the pane now shows, from scratch.
function start(seen, session) {
  seen.session = session;
  seen.state = null;
  seen.permissions.clear();
  seen.costs.clear();
  seen.usage = null;
  seen.acceptedPromptID = undefined;
}

function said(event, seen, state, window) {
  const properties = event.properties ?? {};
  const info = properties.info ?? {};
  switch (event.type) {
    case "session.created":
      start(seen, info.id);
      return [["--clear"], ["--agent", "opencode", "--session-id", info.id]];
    case "session.status":
      if (properties.status?.type === "idle" || seen.permissions.size > 0) {
        return [];
      }
      return state("working");
    case "permission.asked":
      seen.permissions.add(properties.id);
      return state("blocked");
    case "permission.replied":
      seen.permissions.delete(properties.requestID);
      return seen.permissions.size > 0 ? [] : state("working");
    case "session.idle":
      seen.permissions.clear();
      return state("idle");
    case "message.updated":
      return usage(info, seen, window);
    default:
      return [];
  }
}

function usage(message, seen, window) {
  const total = message.tokens?.total;
  if (message.role !== "assistant" || !total) {
    return [];
  }
  const model = `${message.providerID}/${message.modelID}`;
  const said = ["--context-tokens", String(Math.round(total)), "--model", model];
  const limit = window(message.providerID, message.modelID);
  if (limit > 0) {
    said.unshift("--context-window-tokens", String(Math.round(limit)));
  }
  return once([...said, ...spent(message, seen)], seen);
}

// A sub-agent's message: its cost, and nothing of its context, which is not the session's.
function spend(message, seen) {
  if (message.role !== "assistant" || !message.tokens?.total) {
    return [];
  }
  const cost = spent(message, seen);
  return cost.length > 0 ? once(cost, seen) : [];
}

// The session's spend so far, counting this message.
function spent(message, seen) {
  if (typeof message.cost !== "number") {
    return [];
  }
  seen.costs.set(message.id, message.cost);
  const total = [...seen.costs.values()].reduce((sum, cost) => sum + cost, 0);
  return ["--cost-usd", total.toFixed(4)];
}

// `said` as one report, unless it says what the last one did.
function once(said, seen) {
  const key = said.join(" ");
  if (seen.usage === key) {
    return [];
  }
  seen.usage = key;
  return [said];
}

// The context window of each model, from OpenCode's own provider list, asked once.
async function windows(client) {
  const found = new Map();
  try {
    const answer = await client.config.providers();
    for (const provider of answer?.data?.providers ?? []) {
      for (const [id, model] of Object.entries(provider.models ?? {})) {
        found.set(`${provider.id}/${id}`, model.limit?.context);
      }
    }
  } catch {
    // Without it the model is still reported, and context is not.
  }
  return found;
}

// Walks child->parent links to the top-level session id, guarding against cycles.
function rootSession(seen, session) {
  let current = session;
  const visited = new Set();
  while (seen.children.has(current) && !visited.has(current)) {
    visited.add(current);
    current = seen.children.get(current);
  }
  return current;
}

function envWithoutToken() {
  const env = { ...process.env };
  delete env.MUSTER_PANE_TOKEN;
  return env;
}

const EXEC_TIMEOUT_MS = 6000;
const EXEC_MAX_BUFFER = 16 * 1024 * 1024;

function execDaemon(daemon, args, env, input) {
  return new Promise((resolve) => {
    const child = execFile(
      daemon,
      args,
      { timeout: EXEC_TIMEOUT_MS, maxBuffer: EXEC_MAX_BUFFER, env },
      (error, stdout, stderr) =>
        resolve({
          ok: !error,
          stdout: typeof stdout === "string" ? stdout.trimEnd() : "",
          stderr: typeof stderr === "string" ? stderr : "",
        }),
    );
    if (input !== undefined && child.stdin) {
      child.stdin.on("error", () => {});
      child.stdin.end(input);
    }
  });
}

// Whether a `report --read-messages` failure says the daemon binary is too old to know the flag.
function readMessagesFlagUnsupported(result) {
  return !result.ok && !result.stdout.trim() && result.stderr.includes("is not an option");
}

// Resolves a resumed session that did not publish `session.created` and records sub-agent children.
async function resolveTopLevelSession(client, seen, sessionID) {
  if (seen.session !== undefined) {
    return;
  }
  let session;
  try {
    session = await client.session.get({ path: { id: sessionID } });
  } catch {
    return;
  }
  if (session?.data?.id !== sessionID) {
    return;
  }
  if (session.data.parentID) {
    seen.children.set(sessionID, session.data.parentID);
    return;
  }
  if (seen.session === undefined) {
    start(seen, sessionID);
  }
}

// Whether a `delegate mint` failure says the daemon does not support delegated attachments at all,
// so retrying on later events would only waste spawns.
function delegationUnsupported(stderr) {
  return (
    stderr.includes("cannot manage delegated attachments") ||
    stderr.includes("usage: muster-daemon")
  );
}

export const Muster = async ({ client, _musterExec = execDaemon }) => {
  const daemon = process.env.MUSTER_DAEMON;
  if (!daemon) {
    return {};
  }
  const seen = initial();
  let limits = null;
  // An externally supplied token (for example, from an `opencode attach` launcher) is used as-is
  // and never rotated or revoked by this plugin.
  const external = Object.prototype.hasOwnProperty.call(process.env, "MUSTER_PANE_TOKEN");
  let token = external ? process.env.MUSTER_PANE_TOKEN : null;
  let unsupported = false;
  let readMessagesUnsupported = false;

  const mint = async () => {
    if (external || unsupported) {
      return token;
    }
    const result = await _musterExec(daemon, ["delegate", "mint"], envWithoutToken());
    const minted = result.stdout.trim();
    if (result.ok && minted) {
      return minted;
    }
    if (!result.ok && delegationUnsupported(result.stderr)) {
      unsupported = true;
    }
    return null;
  };

  const revoke = async (oldToken) => {
    if (!oldToken) {
      return;
    }
    await _musterExec(daemon, ["delegate", "revoke"], {
      ...envWithoutToken(),
      MUSTER_PANE_TOKEN: oldToken,
    });
  };

  const ensureToken = async () => {
    if (external || unsupported || token !== null) {
      return token;
    }
    token = await mint();
    return token;
  };

  const rotateToken = async () => {
    if (external || unsupported) {
      return token;
    }
    const previous = token;
    const minted = await mint();
    if (minted !== null) {
      token = minted;
      return token;
    }
    token = null;
    if (previous !== null) {
      await revoke(previous);
    }
    return null;
  };

  const send = async (args, input) => {
    const env =
      token !== null
        ? { ...process.env, MUSTER_PANE_TOKEN: token }
        : external
          ? process.env
          : envWithoutToken();
    return _musterExec(daemon, ["report", ...args], env, input);
  };

  // Serialize token lifecycle and reports so a report or shell hook never races with minting or a
  // session switch, and a working report never lands after the idle that followed it.
  let queue = Promise.resolve();
  queue = queue.then(() => ensureToken());
  await queue;

  return {
    event: async ({ event }) => {
      if (event.type === "message.updated" && limits === null) {
        limits = await windows(client);
      }
      const window = (provider, model) => limits?.get(`${provider}/${model}`);
      const previousSession = seen.session;
      const outgoing = reports(event, seen, window);
      const switched =
        previousSession !== undefined &&
        seen.session !== undefined &&
        seen.session !== previousSession;
      if (switched) {
        queue = queue.then(() => rotateToken());
      } else if (outgoing.length > 0) {
        queue = queue.then(() => ensureToken());
      }
      for (const args of outgoing) {
        queue = queue.then(() => send(args));
      }
      await queue;
    },
    "experimental.chat.messages.transform": async (_input, { messages }) => {
      // The turn reads these messages back after saving them. The chat.message hook runs
      // before that save, when another plugin can still change or reject the prompt.
      const prompt = messages.findLast(({ info }) => info.role === "user");
      if (!prompt) {
        return;
      }
      const { id, sessionID } = prompt.info;
      if (
        !sessionID ||
        (seen.session !== undefined && seen.session !== sessionID) ||
        seen.children.has(sessionID) ||
        seen.acceptedPromptID === id
      ) {
        return;
      }
      const text = prompt.parts
        .filter((part) => part.type === "text" && !part.synthetic && !part.ignored)
        .map((part) => part.text)
        .join("\n");
      if (!text) {
        return;
      }
      await (queue = queue.then(async () => {
        await resolveTopLevelSession(client, seen, sessionID);
        await ensureToken();
        if (
          sessionID !== seen.session ||
          seen.children.has(sessionID) ||
          seen.acceptedPromptID === id
        ) {
          return;
        }
        const report = await send(
          [
            "--agent",
            "opencode",
            "--from",
            "submitted-prompt=/text",
            "--from",
            "submitted-prompt-id=/id",
            "--from",
            "accepted-prompt-id=/id",
          ],
          JSON.stringify({ id, text }),
        );
        if (report.ok && seen.session === sessionID) {
          seen.acceptedPromptID = id;
        }
      }));
    },
    "tool.execute.after": async (input, output) => {
      const sessionID = input?.sessionID;
      if (
        readMessagesUnsupported ||
        !sessionID ||
        typeof output?.output !== "string" ||
        seen.state === "idle" ||
        seen.children.has(sessionID) ||
        (seen.session !== undefined && seen.session !== sessionID)
      ) {
        return;
      }
      await (queue = queue.then(async () => {
        if (readMessagesUnsupported) {
          return;
        }
        await resolveTopLevelSession(client, seen, sessionID);
        // OpenCode still fires `tool.execute.after` for a tool aborted by Esc, after
        // `session.idle`. Reading there would mark posts read with no turn running to act on them.
        if (
          seen.state === "idle" ||
          sessionID !== seen.session ||
          seen.children.has(sessionID)
        ) {
          return;
        }
        await ensureToken();
        const args =
          seen.permissions.size === 0 && seen.state === "working"
            ? ["--agent", "opencode", "--state", "working", "--read-messages", "at-work"]
            : ["--agent", "opencode", "--read-messages", "at-work"];
        const result = await send(args);
        if (result.stdout.trim()) {
          output.output = output.output ? `${output.output}\n\n${result.stdout}` : result.stdout;
        } else if (readMessagesFlagUnsupported(result)) {
          readMessagesUnsupported = true;
        }
      }));
    },
    "shell.env": async (input, output) => {
      if (!output?.env) {
        return;
      }
      await queue;
      const session = input?.sessionID;
      if (
        session !== undefined &&
        seen.session !== undefined &&
        rootSession(seen, session) !== seen.session
      ) {
        return;
      }
      const current = await (queue = queue.then(() => ensureToken()));
      if (current) {
        output.env.MUSTER_PANE_TOKEN = current;
      }
    },
  };
};
