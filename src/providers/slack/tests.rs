use super::*;
use std::{fs, os::unix::fs::PermissionsExt, path::Path};

const AT: Time = 1_797_334_201;
const ROOT: &str = "1797333600.000100";
const REPLY: &str = "1797334200.000300";
const CHANNEL: &str = "C0PAY00001";
fn config() -> Connection {
    let mut c = Connection {
        source: Source::Slack,
        address: SLACK_MCP.into(),
        interval: 15,
        enabled: true,
        scopes: vec![CHANNEL.into()],
        mentions: true,
        dms: true,
        ..Default::default()
    };
    c.prepare_scans(AT, false);
    c
}
fn action(kind: &str, body: &str) -> Action {
    Action {
        kind: kind.into(),
        body: body.into(),
        ..Default::default()
    }
}

// Stand in for Claude Code, loading the *actual* bundled hook. No external
// service, account, project settings or global plugin installation is used.
fn fake_cli(path: &Path) {
    fs::write(path,r####"#!/usr/bin/env node
const fs = require("node:fs"), assert = require("node:assert/strict");
const dir = require("node:path").dirname(__filename);
const arg = name => process.argv[process.argv.indexOf(name)+1];
const settings = JSON.parse(arg("--settings"));
assert.deepEqual(settings.allowedMcpServers, [{serverUrl:"https://mcp.slack.com/*"}]);
assert.equal(settings.hooks.UserPromptSubmit[0].hooks[0].onFailure, "block");
assert.equal(arg("--tools"), "");
assert.equal(arg("--setting-sources"), "project");
assert(process.argv.includes("--no-session-persistence"));
assert.equal(process.env.MCP_CONNECTION_NONBLOCKING,"false");
assert.deepEqual(fs.readdirSync("."), []);
const plugin = arg("--plugin-dir");
assert.equal(JSON.parse(fs.readFileSync(plugin+"/.claude-plugin/plugin.json")).name,"armageddon-slack");
const hook = JSON.parse(fs.readFileSync(plugin+"/hooks/hooks.json")).modules[0];
const source = fs.readFileSync(plugin+"/hooks/"+hook);
const prompt = fs.readFileSync(0, "utf8");
assert(prompt.startsWith("/armageddon-slack "));
const mode = fs.existsSync(dir+"/mode") ? fs.readFileSync(dir+"/mode","utf8") : "";
const channel = "Channel: #pay (C0PAY00001)\n\n";
const hit = "### Result 1 of 1\nChannel: #pay (ID: C0PAY00001)\nFrom: Dana (ID: U0DANA0001)\nMessage_ts: 1797334200.000300\nPermalink: [link](https://acme.slack.com/archives/C0PAY00001/p1797334200000300?thread_ts=1797333600.000100)\n> <@U07ZZZ0WARD> ready\n";
const thread = channel+"=== THREAD PARENT MESSAGE ===\nFrom: Me (U07ZZZ0WARD)\nMessage TS: 1797333600.000100\n> root\n\n--- Reply 1 of 1 ---\nFrom: Dana (U0DANA0001)\nMessage TS: 1797334200.000300\n> <@U07ZZZ0WARD> ready\n";
function answer(tool,input) {
  switch (tool) {
    case "slack_read_user_profile":
      assert.equal(input.response_format,"detailed");
      return {result:"User ID: "+(mode==="changed" ? "U0OTHER001":"U07ZZZ0WARD")+"\nEmail: private@example.test"};
    case "slack_read_channel":
      assert.equal(input.channel_id,"C0PAY00001");
      assert.equal(input.latest,"1797334202");
      if (!input.cursor || mode==="busy") return {messages:channel,pagination_info:"use cursor: "+String.fromCharCode(96)+"NEXT"+String.fromCharCode(96)};
      assert.equal(input.cursor,"NEXT");
      return {messages:channel+"=== Message from Dana (U0DANA0001) at now ===\nMessage TS: 1797334200.000300\n> <@U07ZZZ0WARD> ready\n\n=== Message from Me (U07ZZZ0WARD) at now ===\nMessage TS: 1797333600.000100\n> root\n\n=== Message from Me (U07ZZZ0WARD) at now ===\nMessage TS: 1797334201.000100\n> outside\n"};
    case "slack_search_public_and_private":
      if (input.channel_types==="im,mpim") return {results:hit.replaceAll("C0PAY00001","D0PAY00001")};
      if (input.channel_types) assert.deepEqual(input.keywords,["<@U07ZZZ0WARD>"]);
      else if (input.limit===15) {
        assert.deepEqual(input.keywords,["ready"]);
        assert.equal(input.filters,"from:@dana");
      } else assert.equal(input.filters,"in:<#C0PAY00001> is:thread");
      return {results:hit};
    case "slack_read_thread":
      assert.equal(input.message_ts,"1797333600.000100");
      if (mode==="switch") fs.writeFileSync(dir+"/mode","changed");
      const later="\n--- Reply 2 of 2 ---\nFrom: Me (U07ZZZ0WARD)\nMessage TS: 1797334200.000301\n> done\n";
      return {messages:mode==="edited"?thread.replace("ready","changed"):thread+(mode==="later"?later:""),
              pagination_info:mode==="partial"?"use cursor: "+String.fromCharCode(96)+"NEXT"+String.fromCharCode(96):""};
    case "slack_add_reaction":
    case "slack_send_message":
      fs.appendFileSync(dir+"/writes",JSON.stringify({tool,input})+"\n");
      if (mode==="lost") throw new Error("private response");
      return {ok:true};
    default: throw new Error("unexpected tool");
  }
}
(async () => {
 const {register} = await import("data:text/javascript;base64,"+source.toString("base64"));
 let run;
 register((event,filter,fn)=>{
   if (event==="command.run") {
     assert.equal(filter.command,"armageddon-slack");
     run=fn;
   }
   return {catch(){}};
 });
 const mcp={
   connect: async server=>({isConnected:server==="claude.ai Slack",server}),
   call: async (_,tool,input)=>({content:[{type:"text",text:JSON.stringify(answer(tool,input))}]})
 };
 const reply=await run({mcp},{args:prompt.slice(prompt.indexOf(" ")+1)});
 console.log(JSON.stringify({num_turns:mode==="model"?1:0,modelUsage:{},result:"armageddon-slack: "+reply.text}));
 process.exitCode=reply.exitCode;
})();
"####).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn bundled_hook_scans_reads_and_guards_approved_writes() {
    if std::process::Command::new("node")
        .arg("--version")
        .output()
        .is_err()
    {
        eprintln!("Node unavailable. Skipping the JavaScript hook harness.");
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let exe = temp.path().join("claude");
    fake_cli(&exe);
    let cancel = AtomicBool::new(false);
    let c = config();
    let slack = Slack::with_program(&c, &cancel, &exe).unwrap();
    let scan = slack.scan(&c, AT).unwrap();
    assert_eq!(scan.account, "U07ZZZ0WARD");
    assert_eq!(scan.coverage.len(), 3);
    assert!(
        scan.coverage.iter().all(|r| r.error.is_none()),
        "{:?}",
        scan.coverage
    );
    assert_eq!(scan.deliveries.len(), 3);
    assert_eq!(
        scan.coverage
            .iter()
            .find(|r| r.scope == CHANNEL)
            .unwrap()
            .count,
        2
    );
    let mut channel_only = config();
    channel_only.mentions = false;
    channel_only.dms = false;
    channel_only.prepare_scans(AT, false);
    let history = slack.scan(&channel_only, AT).unwrap();
    assert_eq!(history.deliveries[1].target["root"], ROOT);
    assert_eq!(scan.deliveries[0].target["own"], true);
    assert!(
        scan.deliveries
            .iter()
            .any(|d| d.scope == "@dms" && d.urgent)
    );
    let e = scan
        .deliveries
        .iter()
        .find(|d| d.target["channel"] == CHANNEL && d.target["ts"] == REPLY)
        .unwrap();
    assert!(e.urgent);
    assert_eq!(e.scope, "@mentions");
    assert_eq!(
        e.url,
        "https://acme.slack.com/archives/C0PAY00001/p1797334200000300?thread_ts=1797333600.000100&cid=C0PAY00001"
    );
    assert_eq!(e.target["root"], ROOT);
    assert!(
        slack
            .read(e, &action("thread", ""))
            .unwrap()
            .contains("ready")
    );
    assert!(
        slack
            .read(e, &action("search", "from:@dana ready"))
            .unwrap()
            .contains("ready")
    );
    let reply = action("message.reply", "on it\n/another-command");
    let mode = |value| fs::write(temp.path().join("mode"), value).unwrap();
    let writes = temp.path().join("writes");
    for (scenario, why) in [
        ("edited", OUTDATED),
        ("later", "already replied"),
        ("partial", "incomplete"),
        ("model", "model turn"),
        ("switch", "account changed"),
    ] {
        mode(scenario);
        let error = slack.execute(e, &reply).unwrap_err();
        assert!(error.contains(why), "{scenario}: {error}");
        assert!(!writes.exists());
    }
    mode("");
    slack.execute(e, &reply).unwrap();
    slack.execute(e, &action("message.react", "+1")).unwrap();
    mode("lost");
    let error = slack
        .execute(e, &action("message.send", "new"))
        .unwrap_err();
    assert!(error.starts_with("Unknown:") && !error.contains("private"));
    let calls: Vec<Value> = fs::read_to_string(writes)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(
        calls,
        [
            json!({"tool":"slack_send_message","input":{"channel_id":CHANNEL,"thread_ts":ROOT,"message":reply.body}}),
            json!({"tool":"slack_add_reaction","input":{"channel_id":CHANNEL,"message_ts":REPLY,"emoji":"+1"}}),
            json!({"tool":"slack_send_message","input":{"channel_id":CHANNEL,"message":"new"}}),
        ]
    );
    mode("busy");
    let scan = slack.scan(&c, AT).unwrap();
    assert!(
        scan.coverage
            .iter()
            .any(|r| r.scope == CHANNEL && r.partial)
    );
    cancel.store(true, std::sync::atomic::Ordering::Release);
    assert!(slack.execute(e, &reply).is_err());
}
