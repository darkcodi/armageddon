// A local Claude Code command. Only Armageddon supplies the approved bytes.
const NAME = "armageddon-bash";

function answer(body) {
  return { text: JSON.stringify(body), isTextDisplayOnly: true, exitCode: 0 };
}

export function register(on) {
  on("session.start", async ($, e, next) => {
    await $.command.register({ name: NAME, description: "Run an approved Bash command" });
    return next(e);
  });

  on("command.run", { command: NAME }, async ($, e) => {
    const bytes = JSON.parse(e.args);
    if (!Array.isArray(bytes) || !bytes.length || bytes.length > 4096 ||
        !bytes.every(n => Number.isInteger(n) && (n === 10 || (n >= 32 && n <= 126)))) {
      return answer({ refused: true });
    }
    // Check the actual sandbox before passing it any untrusted command.
    const probe = await $.tool.call({
      tool: "Bash",
      command: "if ( : < ../outside ) 2>/dev/null || ( : > .check ) 2>/dev/null; then echo exposed; else echo isolated; fi",
    });
    if (probe.isError || probe.result?.stdout !== "isolated") return answer({ refused: true });
    const task = await $.tool.call({
      tool: "Bash",
      command: String.fromCharCode(...bytes),
      timeout: 15000,
      run_in_background: false,
    });
    if (task.result?.interrupted || task.result?.backgroundTaskId || task.result?.persistedOutputPath) {
      return answer({ refused: true });
    }
    return answer({ text: task.text });
  }).catch(() => answer({ refused: true }));
}
