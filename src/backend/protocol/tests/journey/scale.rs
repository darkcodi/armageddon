//! How long the coordinator takes for each step of a journey in a profile with many events. While
//! it is at work, nothing else that the person does is answered.
use super::*;
use discovery::Change as Edit;

const STORED: usize = 50_000;
/// How long a step may take.
const MOST: Duration = Duration::from_millis(150);
/// How far back they go.
const DAYS: i64 = 180;
/// How many events one item has. A project has a ticket, a merge request and a thread.
const ITEM: usize = 40;

/// An event as the bridges make them. Every other project is the person's own.
fn stored(id: Id, n: usize, [gitlab, slack, jira]: [Id; 3]) -> Event {
    let (project, step) = (n / (3 * ITEM), n % (3 * ITEM));
    let key = 1000 + project;
    let ago = DAYS * DAY * (STORED - n) as i64 / STORED as i64;
    let at = now() - ago - HOUR;
    let own = project.is_multiple_of(2);
    let me = own && step % 3 == 0;
    let text = "One slow client starves the other when both share a budget. ".repeat(4);
    let time = jiff::Timestamp::from_second(at).unwrap();
    let (connection, source, scope, v) = match step / ITEM {
        0 => {
            let subject = format!("gitlab:mr:old/api!{key}");
            let own_id = if step == 0 {
                subject.clone()
            } else {
                format!("gitlab:note:old/api!{key}:{n}")
            };
            let kind = ["change.commented", "change.opened"][usize::from(step == 0)];
            let author = if own { "zzz" } else { "dana" };
            let v = json!({"id":own_id,"kind":kind,"subject":subject,"scope":"project:pay/api",
                "subject_title":format!("!{key} Budget {project} for the payment client"),
                "text":format!("OLD-{key} {text}"),"occurred_at":time,
                "actor":{"id":if me {"42"} else {"19"},"name":if me {"zzz"} else {"dana"},"is_me":me},
                "location":{"ref":"gitlab:project:old/api","label":"old/api"},
                "url":format!("https://gitlab.example.com/old/api/-/merge_requests/{key}#note_{n}"),
                "refs":[format!("jira:issue:OLD-{key}")],
                "context":[{"id":"gitlab:note:0","actor":{"id":"7","name":"sam"},"text":"Why two?"}],
                "fields":{"head_sha":SHA,"state":if project.is_multiple_of(3) {"merged"} else {"opened"},
                    "author":author,"reviewers":["sam"],"source_branch":"work"}});
            (gitlab, Source::GitLab, "project:pay/api", v)
        }
        1 => {
            let subject = format!("jira:issue:OLD-{key}");
            let own_id = if step == ITEM {
                subject.clone()
            } else {
                format!("jira:comment:OLD-{key}:{n}")
            };
            let kind = ["ticket.commented", "ticket.created"][usize::from(step == ITEM)];
            let v = json!({"id":own_id,"kind":kind,"subject":subject,"scope":"project:PAY",
                "subject_title":format!("OLD-{key} Budget {project}"),"text":text,"occurred_at":time,
                "actor":{"id":if me {"557058:zed"} else {"557058:dana"},"name":"Dana Kim","is_me":me},
                "location":{"ref":"jira:project:OLD","label":"OLD"},"refs":[],
                "url":format!("https://jira.example.com/browse/OLD-{key}"),
                "fields":{"status":"In Progress","assignee":if own {"557058:zed"} else {"x"}}});
            (jira, Source::Jira, "project:PAY", v)
        }
        _ => {
            let subject = format!("slack:msg:C0PAY00001:17000{project:05}.000100");
            let own_id = if step == 2 * ITEM {
                subject.clone()
            } else {
                format!("slack:msg:C0PAY00001:17000{project:05}.{n:06}")
            };
            let names = if step == 2 * ITEM {
                format!("OLD-{key}: ")
            } else {
                String::new()
            };
            let refs = (step == 2 * ITEM).then(|| format!("jira:issue:OLD-{key}"));
            let v = json!({"id":own_id,"kind":"message.channel","subject":subject,
                "scope":"channel:C0PAY00001","text":format!("{names}{text}"),"occurred_at":time,
                "subject_title":format!("#payments: OLD-{key}: One slow client starves"),
                "actor":{"id":if me {"U07ZZZ0WARD"} else {"U0DANA0001"},"name":"Dana Kim","is_me":me},
                "location":{"ref":"slack:channel:C0PAY00001","label":"#payments"},
                "refs":refs.into_iter().collect::<Vec<_>>(),"fields":{}});
            (slack, Source::Slack, "channel:C0PAY00001", v)
        }
    };
    let text = |key: &str| v[key].as_str().unwrap_or_default().to_owned();
    let data = Delivery {
        key: text("id"),
        scope: scope.into(),
        title: text("subject_title"),
        body: text("text"),
        url: text("url"),
        at,
        urgent: false,
        target: json!({"object":v["subject"],"own":me,"deleted":false,"requested":false,"v1":v}),
    };
    Event {
        id,
        connection,
        source,
        data: data.into(),
        received: at,
        revision: 1,
        ..Default::default()
    }
}
/// What the agents and the person have made of all that: turns, drafts, talk and batches.
fn history(s: &mut State, streams: &[Id]) {
    let events: Vec<_> = s.events.iter().map(|e| (e.id, e.links.clone())).collect();
    let linked: Vec<_> = events
        .iter()
        .filter(|(_, links)| !links.is_empty())
        .collect();
    let text = "This is what it comes down to, as far as anybody can tell. ".repeat(30);
    for n in 0..2000 {
        let (event, links) = linked[n * linked.len() / 2000];
        let turn = s.queue(links[0], "Lead", text.clone(), vec![*event]);
        (turn.status, turn.result) = ("Completed".into(), text.clone());
        s.message(links[0], "Lead", text.clone(), vec![*event], None);
        if n % 4 == 0 {
            s.propose(Proposal {
                stream: links[0],
                events: vec![*event],
                change: Change::Action("change.comment".into()),
                body: text.clone(),
                ..Default::default()
            });
            // One in ten still waits for the person.
            if n % 40 != 0 {
                s.proposals.last_mut().unwrap().status = Status::Sent;
            }
        }
    }
    for n in 0..1000 {
        let id = s.id();
        let decisions = events.iter().skip(n * 40).take(20);
        let decisions = decisions.map(|(event, links)| Routing {
            event: *event,
            links: links.clone(),
            reason: "It names the ticket".into(),
            ..Default::default()
        });
        s.batches.push(Batch {
            id,
            at: now() - DAY,
            decisions: decisions.collect(),
            cached: false,
        });
    }
    assert_eq!(streams.len(), 40);
}
/// Another month of three services, for an import on top.
fn month(home: &mut Home) {
    let mut g = home.gitlab.lock().unwrap();
    for n in 0..80 {
        let (iid, days) = (2000 + n, 1 + n as i64 * 28 / 80);
        let author = if n % 3 == 0 { 42 } else { 19 };
        g.mr(iid, author, &[42], &format!("Change {n}"), days * DAY);
        g.describe(iid, &format!("For PAY-{n}00"), days * DAY + HOUR);
        for note in 0..6 {
            let id = 10_000 + n * 10 + note;
            g.note(
                iid,
                id,
                19,
                days * DAY - note as i64 * 60,
                "Is this enough?",
            );
        }
    }
    drop(g);
    let mut j = home.jira.lock().unwrap();
    for n in 0..80 {
        let (key, days) = (format!("PAY-{}00", n + 1), 1 + n * 28 / 80);
        j.issue(
            &key,
            &format!("Problem {n}"),
            "It is slow.",
            "zed",
            days * DAY,
        );
        for comment in 0..4 {
            j.comment(&key, "dana", days * DAY - comment * 60, "Still so");
        }
    }
    drop(j);
    let mut all = vec![];
    for n in 0..1500 {
        let room = [PAYMENTS, "D0DANA0001"][n % 2];
        all.push((room, n as i64 * 29 * DAY / 1500 + HOUR));
    }
    home.slack
        .say_all(&all, "What about PAY-700? It is still slow today");
}
fn report(home: &mut Home, what: &str) {
    println!("{what}");
    let mut steps: Vec<_> = std::mem::take(&mut home.steps).into_iter().collect();
    steps.sort_by_key(|(_, (longest, ..))| std::cmp::Reverse(*longest));
    for (step, (longest, all, count)) in steps.into_iter().take(6) {
        println!("    {longest:>9.1?} at most, {all:>9.1?} for {count:>4} of: {step}");
        assert!(longest < MOST, "{step}");
    }
}

#[test]
#[ignore = "a measurement, run it with --release and --nocapture"]
fn what_each_step_costs_with_many_stored_events() {
    if !alone("scale::what_each_step_costs_with_many_stored_events") {
        return;
    }
    let (mut home, ids) = Home::at_work(Lookback::Now, |_| ());
    assert!(home.app.change(|s| {
        let streams: Vec<_> = (0..40)
            .map(|n| s.create(&format!("Old {n}")).unwrap())
            .collect();
        let mut events = vec![];
        for n in 0..STORED {
            let id = s.id();
            let mut e = stored(id, n, ids);
            let project = n / (3 * ITEM);
            if project.is_multiple_of(3) {
                e.links.push(streams[project / 3 % 40]);
            }
            events.push(e);
        }
        s.events = events.into();
        s.intake_cursor = Some(s.next);
        history(s, &streams);
        Ok(())
    }));
    home.steps.clear();
    month(&mut home);
    let start = Instant::now();
    home.restart();
    println!("a restart: {:.1?}", start.elapsed());
    for id in ids {
        home.send(Command::Import(id, Lookback::Days(30)));
    }
    let start = Instant::now();
    home.imported();
    let imported = home.state().events.iter().filter(|e| e.imported).count();
    println!("{imported} imported in {:.1?}", start.elapsed());
    assert!(imported > 2000);
    report(&mut home, "The import");
    home.slack.say(PAYMENTS, "dana", 0, "Anything new?");
    home.scan();
    report(&mut home, "The live scans");
    home.sorted();
    report(
        &mut home,
        "A batch for the Sorting Hat, with changes that only the test makes",
    );

    let plan = r##"
if role == "Discover" and "candidates" in data and task.startswith("Make drafts"):
    note("made", len(edit(*(make(c, title="Work %d" % c["candidate"], selected=True) for c in data["candidates"]))))
elif role == "Discover":
    note("asked", len(call("find_related", text="slow client budget")))
    note("asked", len(call("events_search", query="starves budget nowhere")))
    refs = [dict(bridge="connection-GITLAB", id="gitlab:event:%d" % e["event"]) for d in review["drafts"] for e in d.get("events", []) if "GitLab" in e["what"]]
    note("got", call("events_get", events=refs[:20])[:200])
    note("asked", len(edit(dict(op="rename", draft=review["drafts"][0]["draft"], title="Another name"))))
"##;
    home.plan(&plan.replace("GITLAB", &ids[0].to_string()));
    for (what, days) in [
        ("Discovery of 30 days", 30),
        ("Discovery of everything", DAYS + 1),
    ] {
        let start = Instant::now();
        home.send(Command::FindWork {
            sources: vec![],
            from: now() - days * DAY,
        });
        home.quiet();
        assert_eq!(
            home.review().stage,
            Stage::Ready,
            "{:?}",
            home.review().missing
        );
        let d = home.review();
        let rows: usize = d.drafts.iter().map(|d| d.evidence.len()).sum();
        let (events, drafts) = (d.found.events, d.drafts.len());
        println!(
            "{events} events, {drafts} drafts with {rows} in {:.1?}",
            start.elapsed()
        );
        report(&mut home, what);
        if days == 30 {
            let id = home.review().id;
            home.send(Command::CloseReview(id));
            report(&mut home, "Closing the review");
        }
    }
    let id = home.review().id;
    let revision = |home: &Home| home.review().revision;
    for n in 0..12 {
        let draft = home.review().drafts[n].id;
        let title = format!("Work of mine {n}");
        let changes = vec![Edit::Rename { draft, title }];
        let revision = revision(&home);
        home.send(Command::EditReview {
            id,
            revision,
            changes,
        });
    }
    let revision_ = revision(&home);
    home.send(Command::UndoReview {
        id,
        revision: revision_,
    });
    report(&mut home, "Edits by hand");
    let text = String::from("Is there more about slow clients?");
    home.send(Command::AskReview { id, text });
    home.quiet();
    report(&mut home, "A request in the review");
    home.slack.say(PAYMENTS, "dana", 0, "Anything new now?");
    home.scan();
    report(&mut home, "The live scans beside a review");
    let revision_ = revision(&home);
    home.send(Command::ConfirmReview {
        id,
        revision: revision_,
    });
    report(&mut home, "The confirmation");
    home.quiet();
    report(&mut home, "The briefings");
    home.sorted();
    home.steps.clear();
    let text = String::from("the budget of the payment client, OLD-1400");
    home.send(Command::FindRelated { stream: None, text });
    home.quiet();
    report(&mut home, "A search for related events");
}
