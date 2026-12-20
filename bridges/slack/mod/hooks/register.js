// The Slack bridge's own mod: one command that makes the bridge's Slack calls
// through Claude Code's connection to Slack. No model turn runs.

const COMMAND = "armageddon-slack";
const SERVER = "claude.ai Slack";
// The bridge uses only these tools. The mod refuses every other tool.
const TOOLS = [
  "slack_read_user_profile",
  "slack_read_channel",
  "slack_read_thread",
  "slack_search_public_and_private",
  "slack_send_message",
  "slack_add_reaction",
];
// The connector can still be connecting when the command runs.
const CONNECT_TRIES = 50;
const CONNECT_PAUSE_MS = 100;
// Bound in-flight calls to avoid bursting Slack rate limits on large batches.
const MAX_CONCURRENCY = 6;

// Claude Code shows the text after the mod's name: `armageddon-slack: {...}`.
function answer(body, exitCode) {
  return { text: JSON.stringify(body), isTextDisplayOnly: true, exitCode };
}

async function connect($) {
  let state = await $.mcp.connect(SERVER);
  for (let i = 1; i < CONNECT_TRIES && !state.isConnected; i++) {
    await $.clock.sleep(CONNECT_PAUSE_MS);
    state = await $.mcp.connect(SERVER);
  }
  return state;
}

function isObject(value) {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

async function call($, server, asked) {
  if (!isObject(asked) || !TOOLS.includes(asked.tool)) {
    return { refused: "not a tool of the bridge" };
  }
  if (!isObject(asked.input)) {
    return { refused: "the input is not a JSON object" };
  }
  try {
    const result = await $.mcp.call(server, asked.tool, asked.input);
    return { result: { content: result.content, isError: result.isError } };
  } catch (error) {
    // The call may have reached Slack before it failed.
    return { lost: String(error) };
  }
}

async function runBatch($, server, calls) {
  const results = new Array(calls.length);
  let next = 0;
  async function worker() {
    while (next < calls.length) {
      const i = next++;
      results[i] = await call($, server, calls[i]);
    }
  }
  const workers = Math.min(MAX_CONCURRENCY, calls.length);
  await Promise.all(Array.from({ length: workers }, worker));
  return results;
}

export function register(on) {
  on("session.start", async ($, e, next) => {
    await $.command.register({
      name: COMMAND,
      description: "Make the Slack calls of the Armageddon Slack bridge",
      argumentHint: '{"calls": [{"tool": "...", "input": {}}]}',
    });
    return next(e);
  });

  on("command.run", { command: COMMAND }, async ($, e) => {
    let calls;
    try {
      calls = JSON.parse(e.args).calls;
    } catch {
      calls = undefined;
    }
    if (!Array.isArray(calls)) {
      return answer({ refused: "the arguments are not a list of calls" }, 2);
    }
    const slack = await connect($);
    if (!slack.isConnected) {
      return answer({ connected: false, reason: slack.reason, message: slack.message }, 1);
    }
    const results = await runBatch($, slack.server, calls);
    return answer({ results }, 0);
  }).catch(($, e, next) => {
    // Without this answer, the command would go on to Claude Code itself.
    const failure = next.error ?? { kind: "throw" };
    return answer({ broken: failure.kind + ": " + (failure.message ?? "no message") }, 1);
  });
}
