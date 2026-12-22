-- A small workspace written by v0.3.0's own store (tag v0.3.0, crates/core): the tables that the
-- import reads, without indexes and triggers. All names and texts are made up.
PRAGMA foreign_keys=OFF;
PRAGMA application_id=1095912755;
PRAGMA user_version=1;
BEGIN;
CREATE TABLE hellos (
  bridge_id   TEXT PRIMARY KEY,
  hello       TEXT NOT NULL,
  received_at INTEGER NOT NULL
) STRICT;
INSERT INTO hellos(bridge_id,hello,received_at) VALUES('gitlab','{"protocol":"1.0","bridge":{"name":"gitlab","version":"0.3.0"},"base_url":"http://127.0.0.1:47900","system":"gitlab","state":"ok","account":{"id":"7","name":"me","display_name":"Robin Doe"},"scopes":[{"id":"project:pay/api","label":"project:pay/api","kind":"project","interval_seconds":300}],"event_kinds":["change.review_requested","change.comment","pipeline.finished"],"action_kinds":[{"kind":"test.echo","label":"test.echo","payload_schema":null,"preconditions":[]},{"kind":"change.comment","label":"change.comment","payload_schema":null,"preconditions":[]},{"kind":"change.approve","label":"change.approve","payload_schema":null,"preconditions":[]}],"request_kinds":[{"kind":"test.ping"},{"kind":"object"},{"kind":"change.diff"},{"kind":"scan"}]}',1796209200000000000);
INSERT INTO hellos(bridge_id,hello,received_at) VALUES('slack','{"protocol":"1.0","bridge":{"name":"slack","version":"0.3.0"},"base_url":"http://127.0.0.1:47900","system":"slack","state":"ok","account":{"id":"U0ME","name":"robin"},"scopes":[{"id":"channel:C0123","label":"channel:C0123","kind":"channel","interval_seconds":300},{"id":"channel:C0456","label":"channel:C0456","kind":"channel","interval_seconds":300}],"event_kinds":["message.channel","message.mention"],"action_kinds":[{"kind":"test.echo","label":"test.echo","payload_schema":null,"preconditions":[]},{"kind":"message.reply","label":"message.reply","payload_schema":null,"preconditions":[]},{"kind":"message.send","label":"message.send","payload_schema":null,"preconditions":[]},{"kind":"message.react","label":"message.react","payload_schema":null,"preconditions":[]}],"request_kinds":[{"kind":"test.ping"},{"kind":"thread"},{"kind":"search"},{"kind":"scan"}]}',1796209200000000000);
INSERT INTO hellos(bridge_id,hello,received_at) VALUES('jira','{"protocol":"1.0","bridge":{"name":"jira","version":"0.3.0"},"base_url":"http://127.0.0.1:47900","system":"jira","state":"ok","account":{"id":"557058:robin","name":"robin"},"scopes":[{"id":"project:PAY","label":"project:PAY","kind":"project","interval_seconds":300}],"event_kinds":["ticket.assigned","ticket.comment"],"action_kinds":[{"kind":"test.echo","label":"test.echo","payload_schema":null,"preconditions":[]},{"kind":"ticket.comment","label":"ticket.comment","payload_schema":null,"preconditions":[]},{"kind":"ticket.transition","label":"ticket.transition","payload_schema":null,"preconditions":[]}],"request_kinds":[{"kind":"test.ping"},{"kind":"object"},{"kind":"search"},{"kind":"scan"}]}',1796209200000000000);
INSERT INTO hellos(bridge_id,hello,received_at) VALUES('deploys','{"protocol":"1.0","bridge":{"name":"deploys","version":"0.3.0"},"base_url":"http://127.0.0.1:47900","system":"deploys","state":"ok","account":{"id":"bot","name":"bot"},"scopes":[{"id":"env:prod","label":"env:prod","kind":"environment","interval_seconds":300}],"event_kinds":["x.deploys.finished"],"action_kinds":[{"kind":"test.echo","label":"test.echo","payload_schema":null,"preconditions":[]},{"kind":"x.deploys.rollback","label":"x.deploys.rollback","payload_schema":{"type":"object"},"preconditions":[]}],"request_kinds":[{"kind":"test.ping"},{"kind":"x.deploys.log","params_schema":{"type":"object"},"result_schema":{"type":"object"}}]}',1796209200000000000);
INSERT INTO hellos(bridge_id,hello,received_at) VALUES('notes','{"protocol":"1.0","bridge":{"name":"notes","version":"0.3.0"},"base_url":"http://127.0.0.1:49000","system":"notes","state":"ok","account":{"id":"me","name":"me"},"scopes":[],"event_kinds":["x.notes.saved"],"action_kinds":[{"kind":"test.echo","label":"test.echo","payload_schema":null,"preconditions":[]}],"request_kinds":[{"kind":"test.ping"}]}',1796209200000000000);
CREATE TABLE bridges (
  bridge_id          TEXT PRIMARY KEY,
  name               TEXT NOT NULL,
  created_at         INTEGER NOT NULL,
  enabled            INTEGER NOT NULL CHECK (enabled IN (0, 1)),
  removing           INTEGER NOT NULL DEFAULT 0 CHECK (removing IN (0, 1)),
  mode               TEXT NOT NULL CHECK (mode IN ('command', 'url', 'builtin')),
  program            TEXT,
  path               TEXT,
  args               TEXT,
  cwd                TEXT,
  url                TEXT,
  builtin            TEXT CHECK (builtin IS NULL OR builtin IN ('gitlab', 'jira', 'sentry', 'slack', 'splunk')),
  last_heard_at      INTEGER,
  watched_since      INTEGER NOT NULL DEFAULT 0,
  keyring_generation TEXT,
  keyring_epoch      BLOB,
  link_source        BLOB NOT NULL DEFAULT X'',
  CHECK (mode = 'command' AND program IS NOT NULL AND path IS NOT NULL AND args IS NOT NULL
         AND url IS NULL AND builtin IS NULL
      OR mode = 'url' AND url IS NOT NULL AND program IS NULL AND path IS NULL AND args IS NULL
         AND cwd IS NULL AND builtin IS NULL
      OR mode = 'builtin' AND builtin IS NOT NULL AND program IS NULL AND path IS NULL
         AND args IS NULL AND cwd IS NULL AND url IS NULL)
) STRICT;
INSERT INTO bridges(bridge_id,name,created_at,enabled,removing,mode,program,path,args,cwd,url,builtin,last_heard_at,watched_since,keyring_generation,keyring_epoch,link_source) VALUES('gitlab','GitLab',1796115600000000000,1,0,'builtin',NULL,NULL,NULL,NULL,NULL,'gitlab',NULL,1796115600000000000,NULL,X'04283d55e4e6e101fded739ad5a23ce7',X'2cc0e28a907e1cffede5ff5de7eb98a9');
INSERT INTO bridges(bridge_id,name,created_at,enabled,removing,mode,program,path,args,cwd,url,builtin,last_heard_at,watched_since,keyring_generation,keyring_epoch,link_source) VALUES('slack','Slack',1796115900000000000,1,0,'builtin',NULL,NULL,NULL,NULL,NULL,'slack',NULL,1796115900000000000,NULL,X'717dff474a09f47fe5a37ecc3bfd8581',X'4ba84d2b7c80b24ee91ceb9ff554ed52');
INSERT INTO bridges(bridge_id,name,created_at,enabled,removing,mode,program,path,args,cwd,url,builtin,last_heard_at,watched_since,keyring_generation,keyring_epoch,link_source) VALUES('jira','Jira',1796116200000000000,0,0,'builtin',NULL,NULL,NULL,NULL,NULL,'jira',NULL,1796116200000000000,NULL,X'3be0f76edd4a5b5d34002c4dd608de9d',X'855660abc575e19884bb7897f78b2650');
INSERT INTO bridges(bridge_id,name,created_at,enabled,removing,mode,program,path,args,cwd,url,builtin,last_heard_at,watched_since,keyring_generation,keyring_epoch,link_source) VALUES('sentry','Sentry',1796116500000000000,1,0,'builtin',NULL,NULL,NULL,NULL,NULL,'sentry',NULL,1796116500000000000,NULL,X'70a85c36cfa8ab0467d44ebe7ea343bb',X'db5f6592a5c2eda5b7b9ee5eee495834');
INSERT INTO bridges(bridge_id,name,created_at,enabled,removing,mode,program,path,args,cwd,url,builtin,last_heard_at,watched_since,keyring_generation,keyring_epoch,link_source) VALUES('deploys','Deploys',1796205600000000000,1,0,'command','deploys-bridge','/opt/deploys/bin/deploys bridge','["--env","prod eu"]',NULL,NULL,NULL,NULL,1796205600000000000,NULL,X'd8049a4c7417d131bfd23a47ac34f0b9',X'85a4ba4cb6d386772240174f4e20402e');
INSERT INTO bridges(bridge_id,name,created_at,enabled,removing,mode,program,path,args,cwd,url,builtin,last_heard_at,watched_since,keyring_generation,keyring_epoch,link_source) VALUES('builds','Builds',1796205900000000000,1,0,'command','builds','/opt/builds/builds','[]','/opt/builds',NULL,NULL,NULL,1796205900000000000,NULL,X'2f60fdf52ef9e86c9bbe498c723a3330',X'e55d86599e0a61e600d479823487b752');
INSERT INTO bridges(bridge_id,name,created_at,enabled,removing,mode,program,path,args,cwd,url,builtin,last_heard_at,watched_since,keyring_generation,keyring_epoch,link_source) VALUES('notes','Notes',1796206200000000000,1,0,'url',NULL,NULL,NULL,NULL,'http://127.0.0.1:49000',NULL,NULL,1796206200000000000,NULL,X'9c8a06ed0eb8aff1bfb1782a7ec5bc1e',X'959399f69e3da33718fbb35f52b9ce8b');
INSERT INTO bridges(bridge_id,name,created_at,enabled,removing,mode,program,path,args,cwd,url,builtin,last_heard_at,watched_since,keyring_generation,keyring_epoch,link_source) VALUES('old-jira','Old Jira',1796206800000000000,1,1,'builtin',NULL,NULL,NULL,NULL,NULL,'jira',NULL,1796206800000000000,NULL,X'3902242484a0df546cbcc829896d1dc8',X'7669521e2f7da4b93fbafca4edd6079b');
CREATE TABLE bridge_env (
  bridge_id TEXT NOT NULL REFERENCES bridges (bridge_id) ON DELETE CASCADE,
  position  INTEGER NOT NULL,
  name      TEXT NOT NULL,
  secret    INTEGER NOT NULL CHECK (secret IN (0, 1)),
  value     TEXT,
  CHECK ((secret = 1) = (value IS NULL)),
  PRIMARY KEY (bridge_id, position),
  UNIQUE (bridge_id, name)
) STRICT;
INSERT INTO bridge_env(bridge_id,position,name,secret,value) VALUES('deploys',0,'REGION',0,'eu west');
INSERT INTO bridge_env(bridge_id,position,name,secret,value) VALUES('builds',0,'BUILDS_TOKEN',1,NULL);
CREATE TABLE events (
  rowid       INTEGER PRIMARY KEY,
  bridge_id   TEXT NOT NULL,
  id          TEXT NOT NULL,
  kind        TEXT NOT NULL,
  scope       TEXT,
  subject     TEXT NOT NULL,
  occurred_at INTEGER NOT NULL,
  observed_at INTEGER NOT NULL,
  received_at INTEGER NOT NULL,
  revised_at  INTEGER NOT NULL,
  seen_at     INTEGER NOT NULL,
  deleted     INTEGER NOT NULL CHECK (deleted IN (0, 1)),
  request_id  TEXT,
  scan_id     TEXT,
  revision    INTEGER NOT NULL,
  late        INTEGER NOT NULL CHECK (late IN (0, 1)),
  event       TEXT NOT NULL,
  change_seq  INTEGER NOT NULL DEFAULT 0,
  link_source BLOB DEFAULT X'',
  UNIQUE (bridge_id, id)
) STRICT;
INSERT INTO events(rowid,bridge_id,id,kind,scope,subject,occurred_at,observed_at,received_at,revised_at,seen_at,deleted,request_id,scan_id,revision,late,event,change_seq,link_source) VALUES(1,'slack','slack:msg:C0123:1733994060.000100','message.mention','channel:C0123','slack:msg:C0123:1733994060.000100',1796894460000000000,1796894520000000000,1796894520000000000,1796894520000000000,1796894520000000000,0,NULL,NULL,1,0,'{"id":"slack:msg:C0123:1733994060.000100","kind":"message.mention","occurred_at":"2026-12-10T09:21:00Z","scope":"channel:C0123","subject":"slack:msg:C0123:1733994060.000100","text":"Can you take PAY-42 before Thursday''s release?","actor":{"id":"U0DANA","name":"dana","display_name":"Dana Kim"},"mentions_me":true,"location":{"label":"#team-payments","ref":"slack:channel:C0123","url":"https://acme.slack.com/archives/C0123"},"url":"https://acme.slack.com/archives/C0123/p1733994060000100"}',1,X'4ba84d2b7c80b24ee91ceb9ff554ed52');
INSERT INTO events(rowid,bridge_id,id,kind,scope,subject,occurred_at,observed_at,received_at,revised_at,seen_at,deleted,request_id,scan_id,revision,late,event,change_seq,link_source) VALUES(2,'slack','slack:msg:C0456:1733994070.000100','message.channel','channel:C0456','slack:msg:C0456:1733994070.000100',1796894460000000000,1796894520000000000,1796894520000000000,1796894520000000000,1796894520000000000,0,NULL,NULL,1,0,'{"id":"slack:msg:C0456:1733994070.000100","kind":"message.channel","occurred_at":"2026-12-10T09:21:00Z","scope":"channel:C0456","subject":"slack:msg:C0456:1733994070.000100","text":"Lunch at 12?","actor":{"id":"U0DANA","name":"dana","display_name":"Dana Kim"}}',2,X'4ba84d2b7c80b24ee91ceb9ff554ed52');
INSERT INTO events(rowid,bridge_id,id,kind,scope,subject,occurred_at,observed_at,received_at,revised_at,seen_at,deleted,request_id,scan_id,revision,late,event,change_seq,link_source) VALUES(3,'gitlab','gitlab:review_request:pay/api!118:1012','change.review_requested','project:pay/api','gitlab:mr:pay/api!118',1796894880000000000,1796895000000000000,1796895000000000000,1796895000000000000,1796895000000000000,0,NULL,NULL,1,0,'{"id":"gitlab:review_request:pay/api!118:1012","kind":"change.review_requested","occurred_at":"2026-12-10T09:28:00Z","scope":"project:pay/api","subject":"gitlab:mr:pay/api!118","subject_title":"Cap payment retries","actor":{"id":"1012","name":"sam","display_name":"Sam Patel"},"url":"https://gitlab.example.com/pay/api/-/merge_requests/118","fields":{"head_sha":"a41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e"},"raw":{"object_kind":"merge_request"}}',3,X'2cc0e28a907e1cffede5ff5de7eb98a9');
INSERT INTO events(rowid,bridge_id,id,kind,scope,subject,occurred_at,observed_at,received_at,revised_at,seen_at,deleted,request_id,scan_id,revision,late,event,change_seq,link_source) VALUES(4,'jira','jira:assigned:PAY-42:1','ticket.assigned','project:PAY','jira:issue:PAY-42',1796895540000000000,1796895600000000000,1796895600000000000,1796895600000000000,1796895600000000000,0,NULL,NULL,1,0,'{"id":"jira:assigned:PAY-42:1","kind":"ticket.assigned","occurred_at":"2026-12-10T09:39:00Z","scope":"project:PAY","subject":"jira:issue:PAY-42","subject_title":"PAY-42 Refund rounding","url":"https://acme.atlassian.net/browse/PAY-42","fields":{"status":"In Progress"}}',4,X'855660abc575e19884bb7897f78b2650');
INSERT INTO events(rowid,bridge_id,id,kind,scope,subject,occurred_at,observed_at,received_at,revised_at,seen_at,deleted,request_id,scan_id,revision,late,event,change_seq,link_source) VALUES(5,'deploys','deploys:run:2310','x.deploys.finished','env:prod','deploys:run:2310',1796896680000000000,1796896800000000000,1796896800000000000,1796896800000000000,1796896800000000000,0,NULL,NULL,1,0,'{"id":"deploys:run:2310","kind":"x.deploys.finished","occurred_at":"2026-12-10T09:58:00Z","scope":"env:prod","subject":"deploys:run:2310","title":"v2.31.0 reached prod"}',5,X'85a4ba4cb6d386772240174f4e20402e');
INSERT INTO events(rowid,bridge_id,id,kind,scope,subject,occurred_at,observed_at,received_at,revised_at,seen_at,deleted,request_id,scan_id,revision,late,event,change_seq,link_source) VALUES(6,'pager','pager:alert:checkout-p95','alert.firing','service:checkout','pager:alert:checkout-p95',1796900520000000000,1796900580000000000,1796900580000000000,1796900580000000000,1796900580000000000,0,NULL,NULL,1,0,'{"id":"pager:alert:checkout-p95","kind":"alert.firing","occurred_at":"2026-12-10T11:02:00Z","scope":"service:checkout","subject":"pager:alert:checkout-p95","title":"checkout p95 over 800 ms","text":"910 ms"}',6,X'82c2366fb81b26533bfd392f02217290');
INSERT INTO events(rowid,bridge_id,id,kind,scope,subject,occurred_at,observed_at,received_at,revised_at,seen_at,deleted,request_id,scan_id,revision,late,event,change_seq,link_source) VALUES(7,'slack','slack:msg:C0123:1734249600.000100','message.channel','channel:C0123','slack:msg:C0123:1733994060.000100',1797321540000000000,1797321600000000000,1797321600000000000,1797321600000000000,1797321600000000000,0,NULL,NULL,1,0,'{"id":"slack:msg:C0123:1734249600.000100","kind":"message.channel","occurred_at":"2026-12-15T07:59:00Z","scope":"channel:C0123","subject":"slack:msg:C0123:1733994060.000100","text":"Any news on the rounding?","actor":{"id":"U0DANA","name":"dana","display_name":"Dana Kim"},"location":{"label":"#team-payments","ref":"slack:channel:C0123","url":"https://acme.slack.com/archives/C0123"}}',7,X'4ba84d2b7c80b24ee91ceb9ff554ed52');
INSERT INTO events(rowid,bridge_id,id,kind,scope,subject,occurred_at,observed_at,received_at,revised_at,seen_at,deleted,request_id,scan_id,revision,late,event,change_seq,link_source) VALUES(8,'slack','slack:msg:C0123:1734249610.000100','message.channel','channel:C0123','slack:msg:C0123:1733994060.000100',1797321540000000000,1797321600000000000,1797321600000000000,1797321600000000000,1797321600000000000,0,NULL,NULL,1,0,'{"id":"slack:msg:C0123:1734249610.000100","kind":"message.channel","occurred_at":"2026-12-15T07:59:00Z","scope":"channel:C0123","subject":"slack:msg:C0123:1733994060.000100","text":"Nearly done.","actor":{"id":"U0ME","name":"robin","is_me":true},"location":{"label":"#team-payments","ref":"slack:channel:C0123","url":"https://acme.slack.com/archives/C0123"}}',8,X'4ba84d2b7c80b24ee91ceb9ff554ed52');
INSERT INTO events(rowid,bridge_id,id,kind,scope,subject,occurred_at,observed_at,received_at,revised_at,seen_at,deleted,request_id,scan_id,revision,late,event,change_seq,link_source) VALUES(9,'slack','slack:msg:C0456:1734249620.000100','message.channel','channel:C0456','slack:msg:C0456:1734249620.000100',1797321540000000000,1797321600000000000,1797321600000000000,1797322200000000000,1797322200000000000,1,NULL,NULL,2,0,'{"id":"slack:msg:C0456:1734249620.000100","kind":"message.channel","occurred_at":"2026-12-15T07:59:00Z","scope":"channel:C0456","subject":"slack:msg:C0456:1734249620.000100","text":"A secret","actor":{"id":"U0DANA","name":"dana","display_name":"Dana Kim"},"deleted":true}',10,X'4ba84d2b7c80b24ee91ceb9ff554ed52');
INSERT INTO events(rowid,bridge_id,id,kind,scope,subject,occurred_at,observed_at,received_at,revised_at,seen_at,deleted,request_id,scan_id,revision,late,event,change_seq,link_source) VALUES(10,'slack','slack:msg:C0123:1733900010.000100','message.channel','channel:C0123','slack:msg:C0123:1733900010.000100',1796799600000000000,1797322860000000000,1797322860000000000,1797322860000000000,1797322860000000000,0,'req_01JFQ000000000000000000001',NULL,1,0,'{"id":"slack:msg:C0123:1733900010.000100","kind":"message.channel","occurred_at":"2026-12-09T07:00:00Z","scope":"channel:C0123","subject":"slack:msg:C0123:1733900010.000100","text":"Found by a thread","actor":{"id":"U0DANA","name":"dana","display_name":"Dana Kim"},"request_id":"req_01JFQ000000000000000000001"}',11,X'4ba84d2b7c80b24ee91ceb9ff554ed52');
INSERT INTO events(rowid,bridge_id,id,kind,scope,subject,occurred_at,observed_at,received_at,revised_at,seen_at,deleted,request_id,scan_id,revision,late,event,change_seq,link_source) VALUES(11,'slack','slack:msg:C0123:1733900020.000100','message.channel','channel:C0123','slack:msg:C0123:1733900020.000100',1796799600000000000,1797322860000000000,1797322860000000000,1797322860000000000,1797322860000000000,0,'req_01JFQ000000000000000000002',NULL,1,0,'{"id":"slack:msg:C0123:1733900020.000100","kind":"message.channel","occurred_at":"2026-12-09T07:00:00Z","scope":"channel:C0123","subject":"slack:msg:C0123:1733900020.000100","text":"Found by a scan","actor":{"id":"U0DANA","name":"dana","display_name":"Dana Kim"},"request_id":"req_01JFQ000000000000000000002"}',12,X'4ba84d2b7c80b24ee91ceb9ff554ed52');
CREATE TABLE scan_reports (
  seq         INTEGER PRIMARY KEY,
  bridge_id   TEXT NOT NULL,
  scan_id     TEXT NOT NULL,
  run_id      TEXT,
  scope       TEXT NOT NULL,
  window_from INTEGER NOT NULL,
  window_to   INTEGER NOT NULL CHECK (window_to >= window_from),
  status      TEXT NOT NULL CHECK (status IN ('complete', 'partial', 'failed')),
  events      INTEGER NOT NULL,
  started_at  INTEGER NOT NULL,
  finished_at INTEGER NOT NULL,
  received_at INTEGER NOT NULL,
  clamped     INTEGER NOT NULL CHECK (clamped IN (0, 1)),
  request_id  TEXT,
  report      TEXT NOT NULL,
  UNIQUE (bridge_id, scan_id)
) STRICT;
INSERT INTO scan_reports(seq,bridge_id,scan_id,run_id,scope,window_from,window_to,status,events,started_at,finished_at,received_at,clamped,request_id,report) VALUES(1,'gitlab','scan_01JFQ000000000000000000000',NULL,'project:pay/api',1797318000000000000,1797319800000000000,'complete',0,1797319800000000000,1797319800000000000,1797323460000000000,0,NULL,'{"scan_id":"scan_01JFQ000000000000000000000","scope":"project:pay/api","window":{"from":"2026-12-15T07:00:00Z","to":"2026-12-15T07:30:00Z"},"status":"complete","events":0,"started_at":"2026-12-15T07:30:00Z","finished_at":"2026-12-15T07:30:00Z"}');
INSERT INTO scan_reports(seq,bridge_id,scan_id,run_id,scope,window_from,window_to,status,events,started_at,finished_at,received_at,clamped,request_id,report) VALUES(2,'gitlab','scan_01JFQ000000000000000000001',NULL,'project:pay/api',1797319800000000000,1797321600000000000,'complete',0,1797321600000000000,1797321600000000000,1797323460000000000,0,NULL,'{"scan_id":"scan_01JFQ000000000000000000001","scope":"project:pay/api","window":{"from":"2026-12-15T07:30:00Z","to":"2026-12-15T08:00:00Z"},"status":"complete","events":0,"started_at":"2026-12-15T08:00:00Z","finished_at":"2026-12-15T08:00:00Z"}');
INSERT INTO scan_reports(seq,bridge_id,scan_id,run_id,scope,window_from,window_to,status,events,started_at,finished_at,received_at,clamped,request_id,report) VALUES(3,'gitlab','scan_01JFQ000000000000000000002',NULL,'project:pay/api',1797321600000000000,1797323400000000000,'partial',0,1797323400000000000,1797323400000000000,1797323460000000000,0,NULL,'{"scan_id":"scan_01JFQ000000000000000000002","scope":"project:pay/api","window":{"from":"2026-12-15T08:00:00Z","to":"2026-12-15T08:30:00Z"},"status":"partial","events":0,"started_at":"2026-12-15T08:30:00Z","finished_at":"2026-12-15T08:30:00Z","error":{"code":"rate_limited","message":"Try again later"}}');
INSERT INTO scan_reports(seq,bridge_id,scan_id,run_id,scope,window_from,window_to,status,events,started_at,finished_at,received_at,clamped,request_id,report) VALUES(4,'deploys','scan_01JFQ000000000000000000003',NULL,'env:prod',1797318000000000000,1797321900000000000,'complete',0,1797321900000000000,1797321900000000000,1797323460000000000,0,NULL,'{"scan_id":"scan_01JFQ000000000000000000003","scope":"env:prod","window":{"from":"2026-12-15T07:00:00Z","to":"2026-12-15T08:05:00Z"},"status":"complete","events":0,"started_at":"2026-12-15T08:05:00Z","finished_at":"2026-12-15T08:05:00Z"}');
CREATE TABLE playbooks (
  id                   TEXT    PRIMARY KEY,
  name                 TEXT    NOT NULL UNIQUE,
  enabled              INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
  prompt               TEXT    NOT NULL,
  autonomy             TEXT    NOT NULL DEFAULT 'propose_only'
                       CHECK (autonomy IN ('propose_only', 'autonomous_read_subagents', 'autonomous_write_subagents')),
  model                TEXT,
  max_runs_per_hour    INTEGER NOT NULL DEFAULT 3 CHECK (max_runs_per_hour >= 1),
  max_open_per_subject INTEGER NOT NULL DEFAULT 1 CHECK (max_open_per_subject >= 1),
  per_run_micros       INTEGER CHECK (per_run_micros IS NULL OR per_run_micros >= 10000),
  preset               TEXT,
  created_at           INTEGER NOT NULL,
  updated_at           INTEGER NOT NULL
) STRICT;
INSERT INTO playbooks(id,name,enabled,prompt,autonomy,model,max_runs_per_hour,max_open_per_subject,per_run_micros,preset,created_at,updated_at) VALUES('pb_01M8XNHE8083WB3N7782YFK4XT','Reply to questions',1,'When a teammate asks me something, draft a short reply.','propose_only',NULL,3,1,NULL,NULL,1796292000000000000,1796292000000000000);
INSERT INTO playbooks(id,name,enabled,prompt,autonomy,model,max_runs_per_hour,max_open_per_subject,per_run_micros,preset,created_at,updated_at) VALUES('pb_01M8XNK8V04WXCH2WVSQ7DDZ1Q','Old habit',0,'Do nothing.','propose_only',NULL,3,1,NULL,NULL,1796292060000000000,1796292060000000000);
CREATE TABLE workstreams (
  id              TEXT PRIMARY KEY,
  title           TEXT NOT NULL,
  goal            TEXT,
  state           TEXT NOT NULL CHECK (state IN ('next', 'doing', 'waiting', 'done', 'archived')),
  priority        TEXT NOT NULL DEFAULT 'normal' CHECK (priority IN ('urgent', 'high', 'normal', 'low')),
  lead_session_id TEXT REFERENCES agent_sessions (id) ON DELETE SET NULL,
  looked_at       INTEGER,
  done_at         INTEGER,
  create_key      TEXT,
  create_digest   BLOB,
  created_at      INTEGER NOT NULL,
  updated_at      INTEGER NOT NULL
) STRICT;
INSERT INTO workstreams(id,title,goal,state,priority,lead_session_id,looked_at,done_at,create_key,create_digest,created_at,updated_at) VALUES('ws_01M9FPAF804PYD6Z0FM0J74ND0','PAY-42 Refund rounding','Round partial refunds half to even, per currency.','doing','normal',NULL,NULL,NULL,'new-1',X'8f5171f329d136602e573a34412b41cb5210bf563c55a15fbfc44106f11dc5ca',1796896800000000000,1796904240000000000);
INSERT INTO workstreams(id,title,goal,state,priority,lead_session_id,looked_at,done_at,create_key,create_digest,created_at,updated_at) VALUES('ws_01M9FTAMT0387N476C79RYKSW8','Checkout latency',NULL,'waiting','normal',NULL,NULL,NULL,'new-2',X'15c5ded5b4a5864cd33c9486b8108f07d73b8e2592386c08189d75faf779072c',1796901000000000000,1796902200000000000);
INSERT INTO workstreams(id,title,goal,state,priority,lead_session_id,looked_at,done_at,create_key,create_digest,created_at,updated_at) VALUES('ws_01M8XJ3JM0ATSFXGTV3RYFZY51','Release 2.30','Ship 2.30 on Thursday.','done','normal',NULL,NULL,1796490000000000000,'new-3',X'd37f1163a4a07fe558d9269222b654dec152fba928a32169bc710709e8e2aa6a',1796288400000000000,1796490000000000000);
INSERT INTO workstreams(id,title,goal,state,priority,lead_session_id,looked_at,done_at,create_key,create_digest,created_at,updated_at) VALUES('ws_01M8VA0EG0HZRSQDSETJYDSHN0','Move to minor units',NULL,'archived','normal',NULL,NULL,NULL,'new-4',X'5a51c7ff59627a0e2611ba9be47832ce838742c42f4b14e3d9692a55764aff78',1796212800000000000,1796374800000000000);
INSERT INTO workstreams(id,title,goal,state,priority,lead_session_id,looked_at,done_at,create_key,create_digest,created_at,updated_at) VALUES('ws_01M9FV63Q0986KPJBKM7918PV7','Review: pay/api!118','Answer Sam.','next','normal',NULL,NULL,NULL,NULL,NULL,1796901900000000000,1796902800000000000);
CREATE TABLE workstream_folders (
  workstream_id TEXT    NOT NULL REFERENCES workstreams (id) ON DELETE CASCADE,
  path          TEXT    NOT NULL,
  added_at      INTEGER NOT NULL,
  PRIMARY KEY (workstream_id, path)
) STRICT;
INSERT INTO workstream_folders(workstream_id,path,added_at) VALUES('ws_01M9FPAF804PYD6Z0FM0J74ND0','/srv/pay/api',1796896800000000000);
CREATE TABLE workstream_events (
  workstream_id     TEXT    NOT NULL REFERENCES workstreams (id) ON DELETE CASCADE,
  bridge_id         TEXT    NOT NULL,
  event_id          TEXT    NOT NULL,
  linked_at         INTEGER NOT NULL,
  linked_by         TEXT    NOT NULL CHECK (linked_by IN ('categorizer', 'user', 'proposal')),
  delivered_to_lead INTEGER NOT NULL DEFAULT 0 CHECK (delivered_to_lead IN (0, 1)),
  PRIMARY KEY (workstream_id, bridge_id, event_id)
) STRICT;
INSERT INTO workstream_events(workstream_id,bridge_id,event_id,linked_at,linked_by,delivered_to_lead) VALUES('ws_01M9FPAF804PYD6Z0FM0J74ND0','slack','slack:msg:C0123:1733994060.000100',1796901600000000000,'categorizer',0);
INSERT INTO workstream_events(workstream_id,bridge_id,event_id,linked_at,linked_by,delivered_to_lead) VALUES('ws_01M9FPAF804PYD6Z0FM0J74ND0','jira','jira:assigned:PAY-42:1',1796901600000000000,'categorizer',0);
INSERT INTO workstream_events(workstream_id,bridge_id,event_id,linked_at,linked_by,delivered_to_lead) VALUES('ws_01M9FV63Q0986KPJBKM7918PV7','gitlab','gitlab:review_request:pay/api!118:1012',1796901900000000000,'proposal',0);
INSERT INTO workstream_events(workstream_id,bridge_id,event_id,linked_at,linked_by,delivered_to_lead) VALUES('ws_01M9FTAMT0387N476C79RYKSW8','pager','pager:alert:checkout-p95',1796901960000000000,'proposal',0);
INSERT INTO workstream_events(workstream_id,bridge_id,event_id,linked_at,linked_by,delivered_to_lead) VALUES('ws_01M9FTAMT0387N476C79RYKSW8','deploys','deploys:run:2310',1796902200000000000,'user',0);
CREATE TABLE workstream_proposals (
  id                     TEXT PRIMARY KEY,
  title                  TEXT NOT NULL,
  goal                   TEXT,
  priority               TEXT NOT NULL DEFAULT 'normal' CHECK (priority IN ('urgent', 'high', 'normal', 'low')),
  folders_json           TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(folders_json)),
  why                    TEXT NOT NULL,
  state                  TEXT NOT NULL CHECK (state IN ('pending', 'approved', 'merged', 'discarded')),
  resolved_workstream_id TEXT,
  created_at             INTEGER NOT NULL,
  updated_at             INTEGER NOT NULL
) STRICT;
INSERT INTO workstream_proposals(id,title,goal,priority,folders_json,why,state,resolved_workstream_id,created_at,updated_at) VALUES('wsp_01M9FTWYR0JH55WHD3XFHTRZWF','Review: pay/api!118','Answer Sam.','normal','[]','Nothing open covers it','approved','ws_01M9FV63Q0986KPJBKM7918PV7',1796901600000000000,1796901900000000000);
INSERT INTO workstream_proposals(id,title,goal,priority,folders_json,why,state,resolved_workstream_id,created_at,updated_at) VALUES('wsp_01M9FTWYR0Z2AFF36ETF51DEK0','Checkout alert',NULL,'normal','[]','Nothing open covers it','merged','ws_01M9FTAMT0387N476C79RYKSW8',1796901600000000000,1796901960000000000);
INSERT INTO workstream_proposals(id,title,goal,priority,folders_json,why,state,resolved_workstream_id,created_at,updated_at) VALUES('wsp_01M9FTWYR01JG93TPEQGVYW2D3','Watch v2.31.0',NULL,'normal','[]','Nothing open covers it','discarded',NULL,1796901600000000000,1796902020000000000);
INSERT INTO workstream_proposals(id,title,goal,priority,folders_json,why,state,resolved_workstream_id,created_at,updated_at) VALUES('wsp_01M9WBQFZ054NZX4VN74266PMA','Answer Dana','Tell her when it ships.','normal','[]','Nothing open covers it','pending',NULL,1797321900000000000,1797321900000000000);
CREATE TABLE workstream_proposal_events (
  proposal_id TEXT    NOT NULL REFERENCES workstream_proposals (id) ON DELETE CASCADE,
  bridge_id   TEXT    NOT NULL,
  event_id    TEXT    NOT NULL,
  linked_at   INTEGER NOT NULL,
  PRIMARY KEY (proposal_id, bridge_id, event_id)
) STRICT;
INSERT INTO workstream_proposal_events(proposal_id,bridge_id,event_id,linked_at) VALUES('wsp_01M9FTWYR0JH55WHD3XFHTRZWF','gitlab','gitlab:review_request:pay/api!118:1012',1796901600000000000);
INSERT INTO workstream_proposal_events(proposal_id,bridge_id,event_id,linked_at) VALUES('wsp_01M9FTWYR0Z2AFF36ETF51DEK0','pager','pager:alert:checkout-p95',1796901600000000000);
INSERT INTO workstream_proposal_events(proposal_id,bridge_id,event_id,linked_at) VALUES('wsp_01M9FTWYR01JG93TPEQGVYW2D3','deploys','deploys:run:2310',1796901600000000000);
INSERT INTO workstream_proposal_events(proposal_id,bridge_id,event_id,linked_at) VALUES('wsp_01M9WBQFZ054NZX4VN74266PMA','slack','slack:msg:C0123:1734249600.000100',1797321900000000000);
CREATE TABLE notes (
  id            TEXT    PRIMARY KEY,
  workstream_id TEXT    NOT NULL REFERENCES workstreams (id) ON DELETE CASCADE,
  text          TEXT    NOT NULL CHECK (length(text) BETWEEN 1 AND 4000),
  author        TEXT    NOT NULL,
  at            INTEGER NOT NULL
) STRICT;
INSERT INTO notes(id,workstream_id,text,author,at) VALUES('note_01M9FQF340QS5M3TBK3RV9SG3H','ws_01M9FPAF804PYD6Z0FM0J74ND0','Finance wants half-even, not half-up.','{"by":"you"}',1796898000000000000);
INSERT INTO notes(id,workstream_id,text,author,at) VALUES('note_01M9FQGXQ0095XA9NAXFTQ25WY','ws_01M9FPAF804PYD6Z0FM0J74ND0','The fix belongs in src/billing/rounding.rs.','{"by":"you"}',1796898060000000000);
CREATE TABLE commitments (
  id            TEXT    PRIMARY KEY,
  workstream_id TEXT    NOT NULL REFERENCES workstreams (id) ON DELETE CASCADE,
  to_json       TEXT,
  text          TEXT    NOT NULL CHECK (length(text) BETWEEN 1 AND 500),
  due_date      TEXT    CHECK (due_date IS NULL OR date(due_date) IS due_date),
  done_at       INTEGER,
  created_at    INTEGER NOT NULL,
  updated_at    INTEGER NOT NULL
) STRICT;
INSERT INTO commitments(id,workstream_id,to_json,text,due_date,done_at,created_at,updated_at) VALUES('cmt_01M9FQR830Y7BBZ2W50NXM38NX','ws_01M9FPAF804PYD6Z0FM0J74ND0','{"id":"U0DANA","name":"dana","display_name":"Dana Kim"}','Fix PAY-42 before the release','2026-12-17',NULL,1796898300000000000,1796898300000000000);
INSERT INTO commitments(id,workstream_id,to_json,text,due_date,done_at,created_at,updated_at) VALUES('cmt_01M9FQT2P0ZY1Z0MQE7SA99VE7','ws_01M9FPAF804PYD6Z0FM0J74ND0',NULL,'Tell finance about the rounding',NULL,1796904000000000000,1796898360000000000,1796904000000000000);
CREATE TABLE agent_sessions (
  seq               INTEGER PRIMARY KEY,
  id                TEXT    NOT NULL UNIQUE,
  kind              TEXT    NOT NULL CHECK (kind IN ('lead', 'subagent')),
  capability        TEXT    NOT NULL CHECK (capability IN ('read_only', 'write_folders')),
  workstream_id     TEXT    REFERENCES workstreams (id) ON DELETE SET NULL,
  parent_session_id TEXT    REFERENCES agent_sessions (id) ON DELETE SET NULL,
  playbook_id       TEXT    REFERENCES playbooks (id) ON DELETE SET NULL,
  label             TEXT,
  cwd               TEXT    NOT NULL,
  claude_session_id TEXT    NOT NULL,
  model             TEXT    NOT NULL,
  state             TEXT    NOT NULL,
  state_name        TEXT    NOT NULL CHECK (state_name IN
                    ('queued', 'working', 'needs_you', 'idle', 'live', 'done', 'failed', 'stopped')),
  live_id           TEXT,
  live_pid          INTEGER,
  queued_turn       TEXT,
  given_through     INTEGER NOT NULL DEFAULT 0,
  pressed_through   INTEGER NOT NULL DEFAULT 0,
  started_at        INTEGER NOT NULL,
  ended_at          INTEGER,
  ran_ms            INTEGER NOT NULL CHECK (ran_ms >= 0),
  running_since     INTEGER,
  cost_micros       INTEGER CHECK (cost_micros IS NULL OR cost_micros >= 0),
  host              TEXT    NOT NULL,
  entries_n         INTEGER NOT NULL DEFAULT 0,
  entries_dropped   INTEGER NOT NULL DEFAULT 0,
  rank              INTEGER GENERATED ALWAYS AS
                    (CASE state_name WHEN 'needs_you' THEN 0 WHEN 'working' THEN 1 ELSE 2 END) VIRTUAL,
  CHECK (json_extract(state, '$.state') IS state_name),
  CHECK ((live_id IS NOT NULL) = (state_name = 'live')),
  CHECK (live_id IS NULL OR live_id IS json_extract(state, '$.live')),
  CHECK (live_pid IS NULL OR (live_id IS NOT NULL AND live_pid >= 2)),
  CHECK ((ended_at IS NOT NULL) = (state_name IN ('done', 'failed', 'stopped'))),
  CHECK (running_since IS NULL OR state_name IN ('working', 'needs_you')),
  CHECK (entries_dropped >= 0 AND entries_dropped <= entries_n)
) STRICT;
INSERT INTO agent_sessions(seq,id,kind,capability,workstream_id,parent_session_id,playbook_id,label,cwd,claude_session_id,model,state,state_name,live_id,live_pid,queued_turn,given_through,pressed_through,started_at,ended_at,ran_ms,running_since,cost_micros,host,entries_n,entries_dropped) VALUES(1,'ses_01JFQ000000000000000000001','lead','read_only','ws_01M9FPAF804PYD6Z0FM0J74ND0',NULL,NULL,NULL,'/runs/1','0193f000-0000-7000-8000-000000000001','sonnet','{"state":"queued","why":"at_once","since":"2026-12-10T10:30:00Z"}','queued',NULL,NULL,NULL,0,0,1796898600000000000,NULL,0,NULL,NULL,'{}',4,0);
INSERT INTO agent_sessions(seq,id,kind,capability,workstream_id,parent_session_id,playbook_id,label,cwd,claude_session_id,model,state,state_name,live_id,live_pid,queued_turn,given_through,pressed_through,started_at,ended_at,ran_ms,running_since,cost_micros,host,entries_n,entries_dropped) VALUES(2,'ses_01JFQ000000000000000000002','subagent','read_only','ws_01M9FPAF804PYD6Z0FM0J74ND0',NULL,NULL,'Check the tests','/runs/2','0193f000-0000-7000-8000-000000000002','sonnet','{"state":"queued","why":"at_once","since":"2026-12-10T10:40:00Z"}','queued',NULL,NULL,NULL,0,0,1796899200000000000,NULL,0,NULL,NULL,'{}',1,0);
INSERT INTO agent_sessions(seq,id,kind,capability,workstream_id,parent_session_id,playbook_id,label,cwd,claude_session_id,model,state,state_name,live_id,live_pid,queued_turn,given_through,pressed_through,started_at,ended_at,ran_ms,running_since,cost_micros,host,entries_n,entries_dropped) VALUES(3,'ses_01JFQ000000000000000000003','lead','read_only','ws_01M9FV63Q0986KPJBKM7918PV7',NULL,NULL,NULL,'/runs/3','0193f000-0000-7000-8000-000000000003','sonnet','{"state":"queued","why":"at_once","since":"2026-12-10T11:31:00Z"}','queued',NULL,NULL,NULL,0,0,1796902260000000000,NULL,0,NULL,NULL,'{}',1,0);
CREATE TABLE agent_entries (
  session_seq INTEGER NOT NULL REFERENCES agent_sessions (seq),
  n           INTEGER NOT NULL CHECK (n >= 1),
  at          INTEGER NOT NULL,
  entry       TEXT    NOT NULL,
  PRIMARY KEY (session_seq, n)
) STRICT, WITHOUT ROWID;
INSERT INTO agent_entries(session_seq,n,at,entry) VALUES(1,1,1796898600000000000,'{"entry":"you","text":"What is the smallest fix?"}');
INSERT INTO agent_entries(session_seq,n,at,entry) VALUES(1,2,1796898660000000000,'{"entry":"tool","call":{"tool":"read","path":"src/billing/rounding.rs"},"outcome":{"status":"ok"},"took_ms":100}');
INSERT INTO agent_entries(session_seq,n,at,entry) VALUES(1,3,1796898720000000000,'{"entry":"words","text":"Round once on the total, half to even."}');
INSERT INTO agent_entries(session_seq,n,at,entry) VALUES(1,4,1796898780000000000,'{"entry":"words","text":"I also drafted a reply to Dana."}');
INSERT INTO agent_entries(session_seq,n,at,entry) VALUES(2,1,1796899260000000000,'{"entry":"words","text":"Three tests cover rounding."}');
INSERT INTO agent_entries(session_seq,n,at,entry) VALUES(3,1,1796902320000000000,'{"entry":"words","text":"The retry loop has no upper bound."}');
CREATE TABLE agent_asks (
  seq         INTEGER PRIMARY KEY,
  id          TEXT    NOT NULL UNIQUE,
  session_seq INTEGER NOT NULL REFERENCES agent_sessions (seq),
  run_seq     INTEGER NOT NULL REFERENCES agent_runs (seq),
  ask_key     TEXT    NOT NULL CHECK (length(CAST(ask_key AS BLOB)) BETWEEN 1 AND 256),
  kind        TEXT    NOT NULL CHECK (kind IN ('permission', 'question')),
  what        TEXT    NOT NULL CHECK (json_valid(what) AND json_extract(what, '$.ask') IS kind),
  rule        TEXT    CHECK (rule IS NULL OR json_valid(rule)),
  asked_at    INTEGER NOT NULL,
  state_name  TEXT    NOT NULL
              CHECK (state_name IN ('waiting', 'answered', 'withdrawn', 'expired')),
  answer      TEXT    CHECK (answer IS NULL OR json_valid(answer)),
  answered_by TEXT    CHECK (answered_by IN ('you', 'rule')),
  ended_at    INTEGER,
  needs_you   INTEGER GENERATED ALWAYS AS (state_name = 'waiting') VIRTUAL,
  UNIQUE (session_seq, ask_key),
  CHECK ((rule IS NULL) = (json_extract(what, '$.always_allow') IS NULL)),
  CHECK ((state_name = 'answered') = (answer IS NOT NULL)),
  CHECK ((answer IS NULL) = (answered_by IS NULL)),
  CHECK ((state_name = 'waiting') = (ended_at IS NULL)),
  CHECK (ended_at IS NULL OR ended_at >= asked_at),
  CHECK (answered_by IS NOT 'rule'
         OR (kind = 'permission' AND json_extract(answer, '$.choice') IS 'allow_once')),
  CHECK (state_name <> 'expired' OR kind = 'permission'),
  CHECK (json_extract(answer, '$.choice') IS NOT 'always_allow' OR rule IS NOT NULL)
) STRICT;
CREATE TABLE agent_settings (
  singleton                        INTEGER PRIMARY KEY CHECK (singleton = 1),
  categorizer_model                TEXT    NOT NULL,
  categorizer_debounce_s           INTEGER NOT NULL,
  categorizer_cooldown_s           INTEGER NOT NULL,
  categorizer_fast_lane_cooldown_s INTEGER,
  categorizer_notes                TEXT    NOT NULL DEFAULT '',
  lead_default_model               TEXT    NOT NULL,
  lead_per_run_micros              INTEGER,
  lead_per_day_micros              INTEGER,
  subagent_default_model           TEXT    NOT NULL,
  subagent_at_once                 INTEGER NOT NULL,
  subagent_per_run_micros          INTEGER,
  subagent_per_day_micros          INTEGER,
  total_at_once                    INTEGER NOT NULL,
  total_per_day_micros             INTEGER,
  revision                         INTEGER NOT NULL CHECK (revision BETWEEN 0 AND 4294967295)
) STRICT;
INSERT INTO agent_settings(singleton,categorizer_model,categorizer_debounce_s,categorizer_cooldown_s,categorizer_fast_lane_cooldown_s,categorizer_notes,lead_default_model,lead_per_run_micros,lead_per_day_micros,subagent_default_model,subagent_at_once,subagent_per_run_micros,subagent_per_day_micros,total_at_once,total_per_day_micros,revision) VALUES(1,'haiku',20,300,30,'Lunch plans are noise.','opus',NULL,NULL,'sonnet',4,NULL,NULL,6,NULL,2);
CREATE TABLE requests (
  request_id     TEXT    PRIMARY KEY,
  bridge_id      TEXT    NOT NULL,
  kind           TEXT    NOT NULL,
  params         TEXT    NOT NULL,
  deadline       INTEGER NOT NULL,
  state          TEXT    NOT NULL
                 CHECK (state IN ('created', 'sent', 'completed', 'failed', 'expired')),
  created_at     INTEGER NOT NULL,
  sent_at        INTEGER,
  finished_at    INTEGER,
  error          TEXT,
  outcome        TEXT,
  outcome_status TEXT    CHECK (outcome_status IN ('completed', 'failed')),
  outcome_at     INTEGER,
  events         INTEGER,
  result         TEXT,
  result_valid   INTEGER CHECK (result_valid IN (0, 1)),
  result_problem TEXT,
  agent_session  TEXT    REFERENCES agent_sessions (id),
  agent_key      TEXT
    CHECK ((agent_session IS NULL) = (agent_key IS NULL))
    CHECK (length(agent_key) = 64 AND agent_key NOT GLOB '*[^0-9a-f]*'),
  agent_ended_at INTEGER CHECK (agent_ended_at IS NULL OR agent_session IS NOT NULL),
  agent_error    TEXT    CHECK (agent_error IS NULL OR agent_ended_at IS NOT NULL),
  CHECK ((outcome IS NULL) = (outcome_status IS NULL)),
  CHECK ((outcome IS NULL) OR state = outcome_status),
  CHECK ((result IS NULL) = (result_valid IS NULL)),
  CHECK ((result_valid = 0) = (result_problem IS NOT NULL))
) STRICT;
INSERT INTO requests(request_id,bridge_id,kind,params,deadline,state,created_at,sent_at,finished_at,error,outcome,outcome_status,outcome_at,events,result,result_valid,result_problem,agent_session,agent_key,agent_ended_at,agent_error) VALUES('req_01JFQ000000000000000000001','slack','thread','{"ref":"slack:msg:C0123:1733994060.000100"}',1797322920000000000,'sent',1797322800000000000,1797322800000000000,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL);
INSERT INTO requests(request_id,bridge_id,kind,params,deadline,state,created_at,sent_at,finished_at,error,outcome,outcome_status,outcome_at,events,result,result_valid,result_problem,agent_session,agent_key,agent_ended_at,agent_error) VALUES('req_01JFQ000000000000000000002','slack','scan','{}',1797322920000000000,'sent',1797322800000000000,1797322800000000000,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL);
CREATE TABLE proposals (
  seq                   INTEGER PRIMARY KEY,
  id                    TEXT    NOT NULL UNIQUE,
  workstream_id         TEXT    REFERENCES workstreams (id) ON DELETE SET NULL,
  playbook_id           TEXT    REFERENCES playbooks (id) ON DELETE SET NULL,
  origin                TEXT    NOT NULL DEFAULT 'system'
                        CHECK (origin IN ('playbook', 'proactive', 'user_chat', 'system')),
  created_at            INTEGER NOT NULL,
  about                 TEXT,
  place                 TEXT,
  cause                 TEXT,
  why_now               TEXT,
  bridge_id             TEXT,
  kind                  TEXT,
  suggestion            TEXT,
  revision              INTEGER,
  state                 TEXT    NOT NULL,
  state_name            TEXT    NOT NULL CHECK (state_name IN ('pending', 'counting_down', 'sending', 'sent',
                          'failed', 'not_sent', 'unknown', 'expired', 'stale', 'deferred', 'hidden',
                          'rejected', 'dismissed', 'accepted', 'withdrawn')),
  state_at              INTEGER NOT NULL,
  needs_you             INTEGER NOT NULL CHECK (needs_you IN (0, 1)),
  dev_key               TEXT    UNIQUE,
  deferred_until        INTEGER,
  target                TEXT,
  suggestion_key        TEXT,
  agent_session         INTEGER REFERENCES agent_sessions (seq),
  orphaned              INTEGER NOT NULL DEFAULT 0
                        CHECK (orphaned = 0 OR (orphaned = 1 AND bridge_id IS NOT NULL)),
  sender_changed        INTEGER NOT NULL DEFAULT 0
                        CHECK (sender_changed = 0 OR (sender_changed = 1 AND orphaned = 1)),
  suggestion_generation INTEGER NOT NULL DEFAULT 0 CHECK (suggestion_generation >= 0),
  CHECK (bridge_id IS NOT NULL AND kind IS NOT NULL AND revision IS NOT NULL AND suggestion IS NULL
      OR bridge_id IS NULL AND kind IS NULL AND revision IS NULL AND suggestion IS NOT NULL),
  CHECK (suggestion_key IS NULL OR suggestion IS NOT NULL),
  FOREIGN KEY (id, revision) REFERENCES revisions (proposal_id, n) DEFERRABLE INITIALLY DEFERRED
) STRICT;
INSERT INTO proposals(seq,id,workstream_id,playbook_id,origin,created_at,about,place,cause,why_now,bridge_id,kind,suggestion,revision,state,state_name,state_at,needs_you,dev_key,deferred_until,target,suggestion_key,agent_session,orphaned,sender_changed,suggestion_generation) VALUES(1,'prop_01M9FR8QE0VKEF73MGE0CK6P40','ws_01M9FPAF804PYD6Z0FM0J74ND0',NULL,'proactive',1796898840000000000,'{"id":"U0DANA","name":"dana","display_name":"Dana Kim"}','{"label":"#team-payments","ref":"slack:channel:C0123","url":"https://acme.slack.com/archives/C0123"}',NULL,'Dana asked','slack','message.reply',NULL,1,'{"state":"sent","approval":{"by":"you","at":"2026-12-10T10:50:00Z","revision":1,"idempotency_key":"act_01M9FS60Y033BJ0XX6TAZ1E4C8","deadline":"2026-12-10T11:05:00Z"},"at":"2026-12-10T10:51:00Z","receipt":{"external_id":"1733999460.000300","ref":"slack:msg:C0123:1733999460.000300","url":"https://acme.slack.com/archives/C0123/p1733999460000300"},"confirmed":"bridge"}','sent',1796899860000000000,0,NULL,NULL,'slack:msg:C0123:1733994060.000100',NULL,1,0,0,0);
INSERT INTO proposals(seq,id,workstream_id,playbook_id,origin,created_at,about,place,cause,why_now,bridge_id,kind,suggestion,revision,state,state_name,state_at,needs_you,dev_key,deferred_until,target,suggestion_key,agent_session,orphaned,sender_changed,suggestion_generation) VALUES(2,'prop_01M9FSF5X0G5HWNBYHRH62XBQ4','ws_01M9FPAF804PYD6Z0FM0J74ND0',NULL,'proactive',1796900100000000000,NULL,'{"label":"PAY-42","ref":"jira:issue:PAY-42"}',NULL,'The fix is up','jira','ticket.transition',NULL,1,'{"state":"pending"}','pending',1796900100000000000,1,NULL,NULL,'jira:issue:PAY-42',NULL,1,0,0,0);
INSERT INTO proposals(seq,id,workstream_id,playbook_id,origin,created_at,about,place,cause,why_now,bridge_id,kind,suggestion,revision,state,state_name,state_at,needs_you,dev_key,deferred_until,target,suggestion_key,agent_session,orphaned,sender_changed,suggestion_generation) VALUES(3,'prop_01M9FVMRF0RTSPT0AXH685QHVB','ws_01M9FV63Q0986KPJBKM7918PV7',NULL,'proactive',1796902380000000000,NULL,'{"label":"pay/api!118","ref":"gitlab:mr:pay/api!118"}',NULL,'Sam asked for a review','gitlab','change.comment',NULL,1,'{"state":"unknown","approval":{"by":"you","at":"2026-12-10T11:35:00Z","revision":1,"idempotency_key":"act_01M9FVRDN0ZNEXHD3VCJ256EW0","deadline":"2026-12-10T11:50:00Z"},"since":"2026-12-10T11:36:00Z"}','unknown',1796902560000000000,1,NULL,NULL,'gitlab:mr:pay/api!118',NULL,3,0,0,0);
INSERT INTO proposals(seq,id,workstream_id,playbook_id,origin,created_at,about,place,cause,why_now,bridge_id,kind,suggestion,revision,state,state_name,state_at,needs_you,dev_key,deferred_until,target,suggestion_key,agent_session,orphaned,sender_changed,suggestion_generation) VALUES(4,'prop_01M9FW1JM047M784MFN5HZ7VHW','ws_01M9FV63Q0986KPJBKM7918PV7',NULL,'proactive',1796902800000000000,NULL,'{"label":"pay/api!118","ref":"gitlab:mr:pay/api!118"}',NULL,'The review is done','gitlab','change.approve',NULL,1,'{"state":"failed","approval":{"by":"you","at":"2026-12-10T11:41:00Z","revision":1,"idempotency_key":"act_01M9FW3D70A9W7W6CT3886660S","deadline":"2026-12-10T11:56:00Z"},"at":"2026-12-10T11:42:00Z","error":{"code":"upstream_error","message":"GitLab said no: 403"},"confirmed":"bridge"}','failed',1796902920000000000,1,NULL,NULL,'gitlab:mr:pay/api!118',NULL,3,0,0,0);
INSERT INTO proposals(seq,id,workstream_id,playbook_id,origin,created_at,about,place,cause,why_now,bridge_id,kind,suggestion,revision,state,state_name,state_at,needs_you,dev_key,deferred_until,target,suggestion_key,agent_session,orphaned,sender_changed,suggestion_generation) VALUES(5,'prop_01M9FW72D0QSMHT18ZYTMA94KK','ws_01M9FPAF804PYD6Z0FM0J74ND0',NULL,'proactive',1796902980000000000,'{"id":"U0DANA","name":"dana","display_name":"Dana Kim"}','{"label":"#team-payments","ref":"slack:channel:C0123","url":"https://acme.slack.com/archives/C0123"}',NULL,'Dana asked','slack','message.reply',NULL,1,'{"state":"rejected","at":"2026-12-10T11:44:00Z","reason":"Too short"}','rejected',1796903040000000000,0,NULL,NULL,'slack:msg:C0123:1733994060.000100',NULL,1,0,0,0);
INSERT INTO proposals(seq,id,workstream_id,playbook_id,origin,created_at,about,place,cause,why_now,bridge_id,kind,suggestion,revision,state,state_name,state_at,needs_you,dev_key,deferred_until,target,suggestion_key,agent_session,orphaned,sender_changed,suggestion_generation) VALUES(6,'prop_01M9FWAQK0D1MJAHPY4Q50N442',NULL,NULL,'system',1796903100000000000,'{"id":"U0DANA","name":"dana","display_name":"Dana Kim"}','{"label":"#team-payments","ref":"slack:channel:C0123","url":"https://acme.slack.com/archives/C0123"}',NULL,'Shows you saw it','slack','message.react',NULL,1,'{"state":"dismissed","at":"2026-12-10T11:46:00Z"}','dismissed',1796903160000000000,0,'p10',NULL,'slack:msg:C0123:1733994060.000100',NULL,NULL,0,0,0);
INSERT INTO proposals(seq,id,workstream_id,playbook_id,origin,created_at,about,place,cause,why_now,bridge_id,kind,suggestion,revision,state,state_name,state_at,needs_you,dev_key,deferred_until,target,suggestion_key,agent_session,orphaned,sender_changed,suggestion_generation) VALUES(7,'prop_01M9FWECS0RVHKDVZZ3FREV4ER','ws_01M9FPAF804PYD6Z0FM0J74ND0',NULL,'proactive',1796903220000000000,'{"id":"U0DANA","name":"dana","display_name":"Dana Kim"}','{"label":"#team-payments","ref":"slack:channel:C0123","url":"https://acme.slack.com/archives/C0123"}',NULL,'Dana asked','slack','message.reply',NULL,1,'{"state":"withdrawn","at":"2026-12-10T11:48:00Z"}','withdrawn',1796903280000000000,0,NULL,NULL,'slack:msg:C0123:1733994060.000100',NULL,1,0,0,0);
INSERT INTO proposals(seq,id,workstream_id,playbook_id,origin,created_at,about,place,cause,why_now,bridge_id,kind,suggestion,revision,state,state_name,state_at,needs_you,dev_key,deferred_until,target,suggestion_key,agent_session,orphaned,sender_changed,suggestion_generation) VALUES(8,'prop_01M9FWKWJ0KP4Q44CJJR5RWPEG','ws_01M9FPAF804PYD6Z0FM0J74ND0',NULL,'proactive',1796903400000000000,'{"id":"U0DANA","name":"dana","display_name":"Dana Kim"}','{"label":"#team-payments","ref":"slack:channel:C0123","url":"https://acme.slack.com/archives/C0123"}',NULL,'Dana waits','slack','message.reply',NULL,1,'{"state":"pending"}','pending',1796903400000000000,1,NULL,NULL,'slack:msg:C0123:1733994060.000100',NULL,1,0,0,0);
INSERT INTO proposals(seq,id,workstream_id,playbook_id,origin,created_at,about,place,cause,why_now,bridge_id,kind,suggestion,revision,state,state_name,state_at,needs_you,dev_key,deferred_until,target,suggestion_key,agent_session,orphaned,sender_changed,suggestion_generation) VALUES(9,'prop_01M9FWQHR0TVKB6XZ9XKM0RJXK','ws_01M9FPAF804PYD6Z0FM0J74ND0',NULL,'proactive',1796903520000000000,NULL,'{"label":"#team-payments","ref":"slack:channel:C0123","url":"https://acme.slack.com/archives/C0123"}',NULL,'Tell the team','slack','message.send',NULL,1,'{"state":"deferred","until":{"on":"time","at":"2026-12-20T09:00:00Z"}}','deferred',1796903580000000000,0,NULL,1797757200000000000,'slack:channel:C0123',NULL,1,0,0,0);
INSERT INTO proposals(seq,id,workstream_id,playbook_id,origin,created_at,about,place,cause,why_now,bridge_id,kind,suggestion,revision,state,state_name,state_at,needs_you,dev_key,deferred_until,target,suggestion_key,agent_session,orphaned,sender_changed,suggestion_generation) VALUES(10,'prop_01M9FWNQ50QZ55F5D2N85G7KX8','ws_01M9FPAF804PYD6Z0FM0J74ND0',NULL,'proactive',1796903460000000000,NULL,NULL,NULL,'Ready to push','gitlab','git.push',NULL,1,'{"state":"sent","approval":{"by":"you","at":"2026-12-10T11:51:00Z","revision":1,"idempotency_key":"act_01M9FWNQ503AK3B8XWE531AK08","deadline":"2026-12-10T12:06:00Z"},"at":"2026-12-10T11:52:00Z","confirmed":"remote"}','sent',1796903520000000000,0,NULL,NULL,'gitlab:mr:pay/api!118',NULL,NULL,0,0,0);
INSERT INTO proposals(seq,id,workstream_id,playbook_id,origin,created_at,about,place,cause,why_now,bridge_id,kind,suggestion,revision,state,state_name,state_at,needs_you,dev_key,deferred_until,target,suggestion_key,agent_session,orphaned,sender_changed,suggestion_generation) VALUES(11,'prop_01M9FWV6Y0S0XVF0HD3P37E5Z3','ws_01M9FPAF804PYD6Z0FM0J74ND0',NULL,'proactive',1796903640000000000,NULL,'{"label":"C0456","ref":"slack:channel:C0456"}',NULL,'Tell oncall','slack','message.send',NULL,1,'{"state":"sending","approval":{"by":"you","at":"2026-12-10T11:55:00Z","revision":1,"idempotency_key":"act_01M9FWX1H0QZTG09S53TEZ2X6N","deadline":"2026-12-10T12:10:00Z"},"step":"sent"}','sending',1796903700000000000,0,NULL,NULL,'slack:channel:C0456',NULL,1,0,0,0);
INSERT INTO proposals(seq,id,workstream_id,playbook_id,origin,created_at,about,place,cause,why_now,bridge_id,kind,suggestion,revision,state,state_name,state_at,needs_you,dev_key,deferred_until,target,suggestion_key,agent_session,orphaned,sender_changed,suggestion_generation) VALUES(12,'prop_01M9FX66G08HQ93F3ZT43PHXH4','ws_01M9FPAF804PYD6Z0FM0J74ND0',NULL,'proactive',1796904000000000000,NULL,NULL,NULL,NULL,NULL,NULL,'{"suggestion":"workstream.add_folder","path":"/srv/pay/api","reason":"The fix belongs there"}',NULL,'{"state":"accepted","at":"2026-12-10T12:00:00Z","workstream":"ws_01M9FPAF804PYD6Z0FM0J74ND0"}','accepted',1796904000000000000,0,NULL,NULL,NULL,NULL,NULL,0,0,1);
INSERT INTO proposals(seq,id,workstream_id,playbook_id,origin,created_at,about,place,cause,why_now,bridge_id,kind,suggestion,revision,state,state_name,state_at,needs_you,dev_key,deferred_until,target,suggestion_key,agent_session,orphaned,sender_changed,suggestion_generation) VALUES(13,'prop_01M9FX9VP0SE0GECHF4MEGVQ65','ws_01M9FPAF804PYD6Z0FM0J74ND0',NULL,'proactive',1796904120000000000,NULL,NULL,NULL,NULL,NULL,NULL,'{"suggestion":"subagent.launch","title":"Find other roundings","task":"Search the code for half-up","capability":"read_only","why":"There may be more"}',NULL,'{"state":"dismissed","at":"2026-12-10T12:02:00Z"}','dismissed',1796904120000000000,0,NULL,NULL,NULL,NULL,NULL,0,0,1);
INSERT INTO proposals(seq,id,workstream_id,playbook_id,origin,created_at,about,place,cause,why_now,bridge_id,kind,suggestion,revision,state,state_name,state_at,needs_you,dev_key,deferred_until,target,suggestion_key,agent_session,orphaned,sender_changed,suggestion_generation) VALUES(14,'prop_01M9FXDGW08TQ4J664QFJ1P9GK','ws_01M9FPAF804PYD6Z0FM0J74ND0',NULL,'proactive',1796904240000000000,NULL,NULL,NULL,NULL,NULL,NULL,'{"suggestion":"promise.add","to":{"id":"U0DANA","name":"dana","display_name":"Dana Kim"},"text":"Fix PAY-42 before the release","due":"2026-12-17"}',NULL,'{"state":"pending"}','pending',1796904240000000000,1,NULL,NULL,NULL,NULL,NULL,0,0,0);
CREATE TABLE revisions (
  proposal_id   TEXT    NOT NULL REFERENCES proposals (id),
  n             INTEGER NOT NULL CHECK (n >= 1),
  payload       TEXT    NOT NULL,
  preconditions TEXT    NOT NULL,
  payload_hash  TEXT    NOT NULL,
  packet        TEXT,
  context       TEXT,
  author        TEXT    NOT NULL,
  created_at    INTEGER NOT NULL,
  agent_key     TEXT
    CHECK (agent_key IS NULL OR length(CAST(agent_key AS BLOB)) BETWEEN 1 AND 512),
  PRIMARY KEY (proposal_id, n),
  CHECK ((packet IS NULL) = (context IS NULL)),
  CHECK (n > 1 OR packet IS NOT NULL)
) STRICT;
INSERT INTO revisions(proposal_id,n,payload,preconditions,payload_hash,packet,context,author,created_at,agent_key) VALUES('prop_01M9FR8QE0VKEF73MGE0CK6P40',1,'{"in":"slack:msg:C0123:1733994060.000100","text":"Yes, I''m on PAY-42 now."}','{}','19f5ac9c5187f5ac0097ef06a8991d9a7b5378cb2fd0023306802fe0112fe216','{"why_now":"Dana asked","provenance":{"by":"agent","kind":"lead","session":"ses_01JFQ000000000000000000001"},"prepared_at":"2026-12-10T10:34:00Z"}','{"events":[{"bridge":"slack","event":{"id":"slack:msg:C0123:1733994060.000100","kind":"message.mention","occurred_at":"2026-12-10T09:21:00Z","scope":"channel:C0123","subject":"slack:msg:C0123:1733994060.000100","text":"Can you take PAY-42 before Thursday''s release?","actor":{"id":"U0DANA","name":"dana","display_name":"Dana Kim"},"mentions_me":true,"location":{"label":"#team-payments","ref":"slack:channel:C0123","url":"https://acme.slack.com/archives/C0123"},"url":"https://acme.slack.com/archives/C0123/p1733994060000100"},"observed_at":"2026-12-10T09:22:00Z","received_at":"2026-12-10T09:22:00Z","revised_at":"2026-12-10T09:22:00Z","revision":1}]}','{"by":"lead","session":"ses_01JFQ000000000000000000001"}',1796898840000000000,'p5');
INSERT INTO revisions(proposal_id,n,payload,preconditions,payload_hash,packet,context,author,created_at,agent_key) VALUES('prop_01M9FSF5X0G5HWNBYHRH62XBQ4',1,'{"comment":"Fix in pay/api!123.","ticket":"jira:issue:PAY-42","to_status":"In Review"}','{}','cda17416647bc8405ddd0a5a8b3e3fa0208b9610865ab2b4ad94b2b53f662caa','{"why_now":"The fix is up","provenance":{"by":"agent","kind":"lead","session":"ses_01JFQ000000000000000000001"},"prepared_at":"2026-12-10T10:55:00Z"}','{"events":[{"bridge":"jira","event":{"id":"jira:assigned:PAY-42:1","kind":"ticket.assigned","occurred_at":"2026-12-10T09:39:00Z","scope":"project:PAY","subject":"jira:issue:PAY-42","subject_title":"PAY-42 Refund rounding","url":"https://acme.atlassian.net/browse/PAY-42","fields":{"status":"In Progress"}},"observed_at":"2026-12-10T09:40:00Z","received_at":"2026-12-10T09:40:00Z","revised_at":"2026-12-10T09:40:00Z","revision":1}]}','{"by":"lead","session":"ses_01JFQ000000000000000000001"}',1796900100000000000,'p6');
INSERT INTO revisions(proposal_id,n,payload,preconditions,payload_hash,packet,context,author,created_at,agent_key) VALUES('prop_01M9FVMRF0RTSPT0AXH685QHVB',1,'{"change":"gitlab:mr:pay/api!118","position":{"line":118,"path":"src/client.rs","side":"new"},"text":"Could we cap the attempts?"}','{}','dce2546f1f3a0b7d9e6f6f9947301327150a9d32845e3e42e4dadc9299a45b5f','{"why_now":"Sam asked for a review","provenance":{"by":"agent","kind":"lead","session":"ses_01JFQ000000000000000000003"},"prepared_at":"2026-12-10T11:33:00Z"}','{"events":[{"bridge":"gitlab","event":{"id":"gitlab:review_request:pay/api!118:1012","kind":"change.review_requested","occurred_at":"2026-12-10T09:28:00Z","scope":"project:pay/api","subject":"gitlab:mr:pay/api!118","subject_title":"Cap payment retries","actor":{"id":"1012","name":"sam","display_name":"Sam Patel"},"url":"https://gitlab.example.com/pay/api/-/merge_requests/118","fields":{"head_sha":"a41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e"}},"observed_at":"2026-12-10T09:30:00Z","received_at":"2026-12-10T09:30:00Z","revised_at":"2026-12-10T09:30:00Z","revision":1}]}','{"by":"lead","session":"ses_01JFQ000000000000000000003"}',1796902380000000000,'p7');
INSERT INTO revisions(proposal_id,n,payload,preconditions,payload_hash,packet,context,author,created_at,agent_key) VALUES('prop_01M9FW1JM047M784MFN5HZ7VHW',1,'{"change":"gitlab:mr:pay/api!118"}','{}','ca90c6d54b9da3c447106b71ec27ed2f6398e3f297060e4e1851ffb9292d1085','{"why_now":"The review is done","provenance":{"by":"agent","kind":"lead","session":"ses_01JFQ000000000000000000003"},"prepared_at":"2026-12-10T11:40:00Z"}','{"events":[{"bridge":"gitlab","event":{"id":"gitlab:review_request:pay/api!118:1012","kind":"change.review_requested","occurred_at":"2026-12-10T09:28:00Z","scope":"project:pay/api","subject":"gitlab:mr:pay/api!118","subject_title":"Cap payment retries","actor":{"id":"1012","name":"sam","display_name":"Sam Patel"},"url":"https://gitlab.example.com/pay/api/-/merge_requests/118","fields":{"head_sha":"a41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e"}},"observed_at":"2026-12-10T09:30:00Z","received_at":"2026-12-10T09:30:00Z","revised_at":"2026-12-10T09:30:00Z","revision":1}]}','{"by":"lead","session":"ses_01JFQ000000000000000000003"}',1796902800000000000,'p8');
INSERT INTO revisions(proposal_id,n,payload,preconditions,payload_hash,packet,context,author,created_at,agent_key) VALUES('prop_01M9FW72D0QSMHT18ZYTMA94KK',1,'{"in":"slack:msg:C0123:1733994060.000100","text":"On it!"}','{}','908d0774c855aa9b13e7e84f3dc8a69db0005f86044b0b906836694798adac3a','{"why_now":"Dana asked","provenance":{"by":"agent","kind":"lead","session":"ses_01JFQ000000000000000000001"},"prepared_at":"2026-12-10T11:43:00Z"}','{"events":[{"bridge":"slack","event":{"id":"slack:msg:C0123:1733994060.000100","kind":"message.mention","occurred_at":"2026-12-10T09:21:00Z","scope":"channel:C0123","subject":"slack:msg:C0123:1733994060.000100","text":"Can you take PAY-42 before Thursday''s release?","actor":{"id":"U0DANA","name":"dana","display_name":"Dana Kim"},"mentions_me":true,"location":{"label":"#team-payments","ref":"slack:channel:C0123","url":"https://acme.slack.com/archives/C0123"},"url":"https://acme.slack.com/archives/C0123/p1733994060000100"},"observed_at":"2026-12-10T09:22:00Z","received_at":"2026-12-10T09:22:00Z","revised_at":"2026-12-10T09:22:00Z","revision":1}]}','{"by":"lead","session":"ses_01JFQ000000000000000000001"}',1796902980000000000,'p9');
INSERT INTO revisions(proposal_id,n,payload,preconditions,payload_hash,packet,context,author,created_at,agent_key) VALUES('prop_01M9FWAQK0D1MJAHPY4Q50N442',1,'{"emoji":"eyes","on":"slack:msg:C0123:1733994060.000100"}','{}','91794dad88058716458a419311dfb7c8823417cc141588689d8c6770ac195718','{"why_now":"Shows you saw it","provenance":{"by":"agent","kind":"lead","session":"ses_01JFQ000000000000000000009"},"prepared_at":"2026-12-10T11:45:00Z"}','{"events":[{"bridge":"slack","event":{"id":"slack:msg:C0123:1733994060.000100","kind":"message.mention","occurred_at":"2026-12-10T09:21:00Z","scope":"channel:C0123","subject":"slack:msg:C0123:1733994060.000100","text":"Can you take PAY-42 before Thursday''s release?","actor":{"id":"U0DANA","name":"dana","display_name":"Dana Kim"},"mentions_me":true,"location":{"label":"#team-payments","ref":"slack:channel:C0123","url":"https://acme.slack.com/archives/C0123"},"url":"https://acme.slack.com/archives/C0123/p1733994060000100"},"observed_at":"2026-12-10T09:22:00Z","received_at":"2026-12-10T09:22:00Z","revised_at":"2026-12-10T09:22:00Z","revision":1}]}','{"by":"dev"}',1796903100000000000,NULL);
INSERT INTO revisions(proposal_id,n,payload,preconditions,payload_hash,packet,context,author,created_at,agent_key) VALUES('prop_01M9FWECS0RVHKDVZZ3FREV4ER',1,'{"in":"slack:msg:C0123:1733994060.000100","text":"Withdrawn words"}','{}','1fd12a0041f74b2c2508858397d8d8526540be7db20a7a00170d67c6107cbcb0','{"why_now":"Dana asked","provenance":{"by":"agent","kind":"lead","session":"ses_01JFQ000000000000000000001"},"prepared_at":"2026-12-10T11:47:00Z"}','{"events":[{"bridge":"slack","event":{"id":"slack:msg:C0123:1733994060.000100","kind":"message.mention","occurred_at":"2026-12-10T09:21:00Z","scope":"channel:C0123","subject":"slack:msg:C0123:1733994060.000100","text":"Can you take PAY-42 before Thursday''s release?","actor":{"id":"U0DANA","name":"dana","display_name":"Dana Kim"},"mentions_me":true,"location":{"label":"#team-payments","ref":"slack:channel:C0123","url":"https://acme.slack.com/archives/C0123"},"url":"https://acme.slack.com/archives/C0123/p1733994060000100"},"observed_at":"2026-12-10T09:22:00Z","received_at":"2026-12-10T09:22:00Z","revised_at":"2026-12-10T09:22:00Z","revision":1}]}','{"by":"lead","session":"ses_01JFQ000000000000000000001"}',1796903220000000000,'p11');
INSERT INTO revisions(proposal_id,n,payload,preconditions,payload_hash,packet,context,author,created_at,agent_key) VALUES('prop_01M9FWKWJ0KP4Q44CJJR5RWPEG',1,'{"in":"slack:msg:C0123:1733994060.000100","text":"The fix is in review, done by Wednesday."}','{}','181312a1d0b4fb0da79884c53e62ef77404e6e6d73106a4eca319d4d85b3be5b','{"why_now":"Dana waits","provenance":{"by":"agent","kind":"lead","session":"ses_01JFQ000000000000000000001"},"prepared_at":"2026-12-10T11:50:00Z"}','{"events":[{"bridge":"slack","event":{"id":"slack:msg:C0123:1733994060.000100","kind":"message.mention","occurred_at":"2026-12-10T09:21:00Z","scope":"channel:C0123","subject":"slack:msg:C0123:1733994060.000100","text":"Can you take PAY-42 before Thursday''s release?","actor":{"id":"U0DANA","name":"dana","display_name":"Dana Kim"},"mentions_me":true,"location":{"label":"#team-payments","ref":"slack:channel:C0123","url":"https://acme.slack.com/archives/C0123"},"url":"https://acme.slack.com/archives/C0123/p1733994060000100"},"observed_at":"2026-12-10T09:22:00Z","received_at":"2026-12-10T09:22:00Z","revised_at":"2026-12-10T09:22:00Z","revision":1}]}','{"by":"lead","session":"ses_01JFQ000000000000000000001"}',1796903400000000000,'p12');
INSERT INTO revisions(proposal_id,n,payload,preconditions,payload_hash,packet,context,author,created_at,agent_key) VALUES('prop_01M9FWQHR0TVKB6XZ9XKM0RJXK',1,'{"text":"PAY-42 ships Thursday.","to":"slack:channel:C0123"}','{}','23ae0bbc9f756a854a5c2e07d9fc48f59f4696269fcb5cb515919d079c56f751','{"why_now":"Tell the team","provenance":{"by":"agent","kind":"lead","session":"ses_01JFQ000000000000000000001"},"prepared_at":"2026-12-10T11:52:00Z"}','{}','{"by":"lead","session":"ses_01JFQ000000000000000000001"}',1796903520000000000,'p13');
INSERT INTO revisions(proposal_id,n,payload,preconditions,payload_hash,packet,context,author,created_at,agent_key) VALUES('prop_01M9FWNQ50QZ55F5D2N85G7KX8',1,'{"author":{"email":"robin@example.com","name":"Robin"},"base":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","branch":"fix/rounding","change":"gitlab:mr:pay/api!118","committer":{"email":"robin@example.com","name":"Robin"},"folder":"/srv/pay/api","message":"Round refunds half to even\n","new":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","remote":"https://gitlab.example.com/pay/api.git"}','{"remote_ref_at":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}','da46181f5af1dde9ca2a4b7cae7246309fdbc2da00c08b5c04fc1e216554fb70','{"why_now":"Ready to push","provenance":{"by":"dev"},"prepared_at":"2026-12-10T11:51:00Z"}','{"push":{"files":[{"path":"src/billing/rounding.rs","status":"modified","old_mode":"regular","new_mode":"regular","hunks":[{"lines":[{"old":1,"text":"a"},{"new":1,"text":"b"}]}]}]}}','{"by":"you"}',1796903460000000000,NULL);
INSERT INTO revisions(proposal_id,n,payload,preconditions,payload_hash,packet,context,author,created_at,agent_key) VALUES('prop_01M9FWV6Y0S0XVF0HD3P37E5Z3',1,'{"text":"Rounding is fixed.","to":"slack:channel:C0456"}','{}','5bc2ac786f64e6cb1da48d54b14da46246dc65f43d126438fa8366fa3db2924c','{"why_now":"Tell oncall","provenance":{"by":"agent","kind":"lead","session":"ses_01JFQ000000000000000000001"},"prepared_at":"2026-12-10T11:54:00Z"}','{}','{"by":"lead","session":"ses_01JFQ000000000000000000001"}',1796903640000000000,'p14');
CREATE TABLE autonomy_levels (
  bridge_id TEXT    NOT NULL,
  kind      TEXT    NOT NULL,
  level     TEXT    NOT NULL CHECK (level IN ('ask', 'countdown', 'auto', 'never')),
  seconds   INTEGER,
  confirmed INTEGER NOT NULL CHECK (confirmed IN (0, 1)),
  set_at    INTEGER NOT NULL,
  PRIMARY KEY (bridge_id, kind),
  CHECK ((level = 'countdown') = (seconds IS NOT NULL)),
  CHECK (seconds IS NULL OR seconds BETWEEN 1 AND 3600),
  CHECK (level <> 'auto' OR confirmed = 1)
) STRICT;
INSERT INTO autonomy_levels(bridge_id,kind,level,seconds,confirmed,set_at) VALUES('slack','message.react','auto',NULL,1,1796374800000000000);
INSERT INTO autonomy_levels(bridge_id,kind,level,seconds,confirmed,set_at) VALUES('gitlab','change.approve','never',NULL,0,1796374800000000000);
CREATE TABLE autonomy_overrides (
  bridge_id TEXT    NOT NULL,
  kind      TEXT    NOT NULL,
  scope     TEXT    NOT NULL,
  level     TEXT    NOT NULL CHECK (level IN ('ask', 'countdown', 'auto', 'never')),
  seconds   INTEGER,
  confirmed INTEGER NOT NULL CHECK (confirmed IN (0, 1)),
  set_at    INTEGER NOT NULL,
  PRIMARY KEY (bridge_id, kind, scope),
  CHECK ((level = 'countdown') = (seconds IS NOT NULL)),
  CHECK (seconds IS NULL OR seconds BETWEEN 1 AND 3600),
  CHECK (level <> 'auto' OR confirmed = 1)
) STRICT;
CREATE TABLE autonomy_request_levels (
  bridge_id TEXT    NOT NULL,
  kind      TEXT    NOT NULL,
  level     TEXT    NOT NULL CHECK (level IN ('auto', 'ask', 'never')),
  set_at    INTEGER NOT NULL,
  PRIMARY KEY (bridge_id, kind)
) STRICT;
INSERT INTO autonomy_request_levels(bridge_id,kind,level,set_at) VALUES('gitlab','change.diff','never',1796374800000000000);
INSERT INTO autonomy_request_levels(bridge_id,kind,level,set_at) VALUES('slack','search','auto',1796374800000000000);
CREATE TABLE rules (
  seq        INTEGER PRIMARY KEY,
  id         TEXT    NOT NULL UNIQUE,
  version    INTEGER NOT NULL,
  name       TEXT    NOT NULL,
  does       TEXT    NOT NULL CHECK (json_valid(does) AND json_type(does, '$.does') IS 'text'),
  origin     TEXT    NOT NULL CHECK (json_valid(origin) AND json_type(origin, '$.origin') IS 'text'),
  enabled    INTEGER NOT NULL CHECK (enabled IN (0, 1)),
  removed    INTEGER NOT NULL CHECK (removed IN (0, 1)),
  applied    INTEGER NOT NULL DEFAULT 0 CHECK (applied BETWEEN 0 AND 4294967295),
  change     TEXT    NOT NULL CHECK (json_valid(change)
    AND json_extract(change, '$.change') IN
      ('added', 'edited', 'enabled', 'disabled', 'removed', 'undone', 'accepted')
    AND (json_extract(change, '$.change') IS 'undone') IS (json_type(change, '$.to') IS NOT NULL)
    AND (json_type(change, '$.to') IS NULL OR (json_type(change, '$.to') IS 'integer'
      AND json_extract(change, '$.to') BETWEEN 1 AND version - 1))
    AND (json_extract(change, '$.change') IS 'accepted')
      IS (json_type(change, '$.proposal') IS NOT NULL)
    AND (json_type(change, '$.proposal') IS NULL OR json_type(change, '$.proposal') IS 'text')),
  updated_at INTEGER NOT NULL
) STRICT;
INSERT INTO rules(seq,id,version,name,does,origin,enabled,removed,applied,change,updated_at) VALUES(1,'rule_01M8XRZ9W05XJ2B5A84X7HVF5J',1,'Keep Slack replies under three sentences','{"does":"guide","bridge":"slack","kind":"message.reply"}','{"origin":"you_said","at":"2026-12-03T11:00:00Z"}',1,0,0,'{"change":"added"}',1796295600000000000);
INSERT INTO rules(seq,id,version,name,does,origin,enabled,removed,applied,change,updated_at) VALUES(2,'rule_01M8XRZ9W086X8RVXAD0X9QQD2',1,'Mention the ticket','{"does":"guide"}','{"origin":"you_said","at":"2026-12-03T11:00:00Z"}',0,0,0,'{"change":"added"}',1796295600000000000);
INSERT INTO rules(seq,id,version,name,does,origin,enabled,removed,applied,change,updated_at) VALUES(3,'rule_01M8XRZ9W0RB53MJT3SZV5H2PB',1,'Never post in #random','{"does":"never","bridge":"slack","target":"slack:channel:C0999"}','{"origin":"you_said","at":"2026-12-03T11:00:00Z"}',1,0,0,'{"change":"added"}',1796295600000000000);
INSERT INTO rules(seq,id,version,name,does,origin,enabled,removed,applied,change,updated_at) VALUES(4,'rule_01M8XRZ9W0TE6W2D8S4WM14N4K',1,'Hide review findings about formatting','{"does":"hide","kind":"change.comment","bridge":"gitlab","findings":["formatting"]}','{"origin":"you_said","at":"2026-12-03T11:00:00Z"}',1,0,0,'{"change":"added"}',1796295600000000000);
INSERT INTO rules(seq,id,version,name,does,origin,enabled,removed,applied,change,updated_at) VALUES(5,'rule_01M8XRZ9W0R5VS76V579JS56AB',1,'Ask before moving OPS tickets','{"does":"ask","bridge":"jira","kind":"ticket.transition","scope":"project:OPS"}','{"origin":"you_said","at":"2026-12-03T11:00:00Z"}',1,0,0,'{"change":"added"}',1796295600000000000);
CREATE TABLE memories (
  seq        INTEGER PRIMARY KEY,
  id         TEXT    NOT NULL UNIQUE,
  version    INTEGER NOT NULL,
  text       TEXT    NOT NULL,
  origin     TEXT    NOT NULL CHECK (json_valid(origin) AND json_type(origin, '$.origin') IS 'text'),
  removed    INTEGER NOT NULL CHECK (removed IN (0, 1)),
  change     TEXT    NOT NULL CHECK (json_valid(change)
    AND json_extract(change, '$.change') IN ('added', 'edited', 'removed', 'undone')
    AND (json_extract(change, '$.change') IS 'undone') IS (json_type(change, '$.to') IS NOT NULL)
    AND (json_type(change, '$.to') IS NULL OR (json_type(change, '$.to') IS 'integer'
      AND json_extract(change, '$.to') BETWEEN 1 AND version - 1))
    AND json_type(change, '$.proposal') IS NULL),
  updated_at INTEGER NOT NULL
) STRICT;
INSERT INTO memories(seq,id,version,text,origin,removed,change,updated_at) VALUES(1,'mem_01M8XSHKT0DQCPWMQGH2G7W2MG',1,'Dana is the PM for PAY.','{"origin":"you_said","at":"2026-12-03T11:10:00Z"}',0,'{"change":"added"}',1796296200000000000);
INSERT INTO memories(seq,id,version,text,origin,removed,change,updated_at) VALUES(2,'mem_01M8XSKED0X2M3WXARV8SRXTDY',2,'Sam is on holiday.','{"origin":"you_said","at":"2026-12-03T11:11:00Z"}',1,'{"change":"removed"}',1796382660000000000);
CREATE TABLE pins (
  seq           INTEGER PRIMARY KEY,
  id            TEXT    NOT NULL UNIQUE,
  kind          TEXT    NOT NULL,
  session       TEXT    REFERENCES agent_sessions (id),
  key           TEXT,
  by            TEXT    CHECK (by IS NULL OR json_valid(by)),
  title         TEXT    NOT NULL,
  workstream_id TEXT    REFERENCES workstreams (id) ON DELETE CASCADE,
  workstream    TEXT,
  bridge_id     TEXT,
  wide          INTEGER NOT NULL CHECK (wide IN (0, 1)),
  version       INTEGER NOT NULL CHECK (version BETWEEN 1 AND 4294967295),
  updated_at    INTEGER NOT NULL,
  until         INTEGER,
  blocks        TEXT    NOT NULL CHECK (json_valid(blocks) AND length(CAST(blocks AS BLOB)) <= 65536),
  ticked        TEXT    NOT NULL DEFAULT '[]' CHECK (json_valid(ticked)),
  gone          TEXT    CHECK (gone IN ('unpinned', 'expired', 'evicted')),
  gone_at       INTEGER,
  CHECK ((gone IS NULL) = (gone_at IS NULL)),
  CHECK ((kind IS 'agent') = (session IS NOT NULL)),
  CHECK ((session IS NULL) = (key IS NULL)),
  CHECK ((session IS NULL) = (by IS NOT NULL)),
  CHECK ((workstream_id IS NULL) = (workstream IS NULL)),
  UNIQUE (session, key)
) STRICT;
INSERT INTO pins(seq,id,kind,session,key,by,title,workstream_id,workstream,bridge_id,wide,version,updated_at,until,blocks,ticked,gone,gone_at) VALUES(1,'pin_01M9FRAJ10EDWDWSFJC4VMHZN1','agent','ses_01JFQ000000000000000000001','status',NULL,'PAY-42',NULL,NULL,NULL,0,1,1796898900000000000,NULL,'[{"block":"text","markdown":"Fix in review"}]','[]',NULL,NULL);
COMMIT;
