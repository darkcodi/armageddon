// Earlier turns in the release workstream. Each wake also seeds the Events list.
use super::fixtures::{Sample, Turn, Turn::*};
use crate::domain::Source::*;

pub(super) const HISTORY: &[Turn] = &[
    Wake(&[
        Sample(
            Jira,
            "07:48",
            "SDK-91  ·  Prepare the 2.4 candidate",
            "Cut a release candidate from the stable branch before the morning review.",
        ),
        Sample(
            GitLab,
            "07:50",
            "Pipeline #7302  ·  acme/sdk",
            "The release branch passed all 312 tests on Python 3.12.",
        ),
    ]),
    Lead(
        "07:51",
        "The release branch is green on Python 3.12. The checklist still has three open items for 2.4. We need to check compatibility, try the upgrade in a real app and write the release notes.",
    ),
    User(
        "Start with compatibility. Which changes will someone upgrading from 2.3 actually notice?",
    ),
    Lead(
        "07:54",
        "There are two additions. A new iterator can fetch every page of invoices, and the client now accepts a timeout per request. I also spotted a change to the default page size in the examples.",
    ),
    User("Just in the examples? Our billing job assumes it gets 100 invoices per page."),
    Lead(
        "07:57",
        "The default in the client is still 100. The new example explicitly asks for 25 so the reader sees a second page. I’ll try the billing job with its existing settings.",
    ),
    Wake(&[Sample(
        Slack,
        "08:02",
        "Priya Rao in #sdk",
        "I can share the billing sandbox. There are 237 invoices for April and a few have the same timestamp.",
    )]),
    Lead(
        "08:03",
        "Priya’s sandbox gives us a useful boundary case. With the current default we should get two full pages and a final page of 37.",
    ),
    User(
        "Compare IDs too. We once got the right count but skipped an invoice and duplicated another.",
    ),
    Lead(
        "08:08",
        "The existing billing job returned 237 distinct IDs on both versions. I ran the new iterator over the same account and got 236. One invoice is missing at the start of page two.",
    ),
    User("Can you narrow it down to a small example?"),
    Lead(
        "08:12",
        "Yes. Three invoices are enough. Give the last two the same creation time and ask for two per page. The iterator uses the last timestamp to request the next page, so it skips the third invoice. The server also supplies a cursor that distinguishes the two.",
    ),
    Wake(&[
        Sample(
            GitLab,
            "08:15",
            "Alex Kim on !418",
            "The cursor fix is ready for review. The iterator now passes next_cursor back unchanged.",
        ),
        Sample(
            Jira,
            "08:16",
            "SDK-104  ·  Missing invoices",
            "Added a reproduction with tied timestamps at a page boundary.",
        ),
    ]),
    Lead(
        "08:17",
        "Alex’s patch uses the server cursor. The three-invoice example now passes locally. The patch also changes when the iterator stops, so I want to check the last page separately.",
    ),
    User(
        "Try an empty account and an exact multiple of the page size. Also check how many requests we make.",
    ),
    Lead(
        "08:21",
        "An empty account made one request. With 200 invoices I saw two requests, both full pages. The second response had no next cursor and the iterator stopped there. The sandbox run now matches all 237 IDs.",
    ),
    User("What if a customer stops after the first match?"),
    Lead(
        "08:23",
        "I stopped after the first invoice and counted one request. The next page is fetched only when the caller asks for an item beyond the current page.",
    ),
    Wake(&[
        Sample(
            GitLab,
            "08:26",
            "Pipeline #7319  ·  Python 3.9 failed",
            "Importing the new iterator fails during test collection on Python 3.9.",
        ),
        Sample(
            Slack,
            "08:27",
            "Jon Lee in #sdk",
            "Two internal tools are still on 3.9. Can we keep the same Python support window for 2.4?",
        ),
    ]),
    Lead(
        "08:28",
        "The 3.9 job failed before it ran a test. The new iterator uses a type annotation that Python 3.9 evaluates at import time. The package still advertises support for 3.9.",
    ),
    User("Keep 3.9. Can we use the same annotation style as the rest of the client?"),
    Lead(
        "08:31",
        "I tried the existing Optional annotation locally. The module imports on 3.9 and the pagination tests pass. Alex has the same change in the latest revision of !418.",
    ),
    User(
        "Run the examples from an installed wheel as well. Last time the source checkout hid a missing file.",
    ),
    Lead(
        "08:34",
        "I built a wheel and installed it in a clean environment outside the repository. The quickstart and invoice export both ran. The type checker did miss something, though. It treats the installed package as untyped.",
    ),
    Wake(&[Sample(
        GitLab,
        "08:37",
        "Pipeline #7328  ·  Compatibility matrix",
        "Python 3.9 through 3.13 passed on the latest revision of !418.",
    )]),
    Lead(
        "08:38",
        "All five Python versions passed. I compared the wheel contents with 2.3 and found the missing file. The py.typed marker is in the source tree but missing from the wheel.",
    ),
    User("Is that new in 2.4?"),
    Lead(
        "08:40",
        "Yes. The 2.3 wheel includes it. The packaging change in !411 moved the client under src and left the marker path pointing at the old directory. I added the new path to a local build and the type checker picked up the invoice type again.",
    ),
    User("Keep a check for that in the release checklist. What’s still open?"),
    Lead(
        "08:43",
        "I’ve added a wheel check to my working notes. We’re waiting for a fresh build with the marker. After that I can run the billing job against the packaged client and finish the upgrade notes.",
    ),
    Wake(&[
        Sample(
            GitLab,
            "08:49",
            "Merge request !421  ·  Package metadata",
            "Include py.typed in the wheel and check for it after installation.",
        ),
        Sample(
            GitLab,
            "08:51",
            "Build #7334  ·  2.4.0rc1",
            "Candidate wheel built with !418 and !421. Available in the staging registry.",
        ),
    ]),
    Lead(
        "08:52",
        "The first candidate is in staging. I downloaded the published wheel and confirmed it includes the marker. The installed example now catches a misspelled invoice field during type checking.",
    ),
    User("Go ahead with the sandbox run. Keep the timeout settings from production."),
    Lead(
        "08:57",
        "The April export finished in 1.8 seconds with the normal five-second timeout. Both versions returned the same 237 invoices in the same order. I also tried the new iterator with a page size of 25. It made ten requests and returned the same IDs.",
    ),
    User(
        "Does the timeout apply to the whole export or to each page? That’s easy to get wrong in the docs.",
    ),
    Lead(
        "09:00",
        "Each request gets its own timeout. A ten-page export can take longer than five seconds overall. I’ll put that next to the iterator example and show how to override it for one request.",
    ),
    Wake(&[
        Sample(
            Slack,
            "09:05",
            "Maya Chen in #sdk",
            "The migration draft says list_invoices now returns an iterator. Do existing callers need to change?",
        ),
        Sample(
            Jira,
            "09:06",
            "SDK-108  ·  Review upgrade guide",
            "Explain which pagination method to use for single-page views and full exports.",
        ),
    ]),
    Lead(
        "09:07",
        "Maya found an error in the draft. The existing list_invoices method still returns a single page. The new iter_invoices method handles pagination. I checked both return values against the candidate wheel.",
    ),
    User("Give me a short paragraph I can paste into the guide."),
    Lead(
        "09:09",
        "Existing calls to list_invoices keep working in 2.4. Use it when you want a single page, such as a table in a dashboard. For a full export, use iter_invoices to fetch each page as you need it. The request timeout applies separately to each page.",
    ),
    User(
        "Good. Include the supported Python versions in the notes, too. Don’t publish anything yet.",
    ),
    Lead(
        "09:11",
        "I’ve kept the notes local and added the tested range of Python 3.9 through 3.13. I’ll wait for the staging smoke test before recommending a release.",
    ),
    Wake(&[
        Sample(
            Splunk,
            "09:18",
            "Staging smoke test  ·  Slow invoice export",
            "Export took 6.4 seconds. The second page was retried after a temporary service error.",
        ),
        Sample(
            GitLab,
            "09:20",
            "Pipeline #7344  ·  Staging smoke test",
            "All 237 invoice IDs matched the baseline after a retry.",
        ),
    ]),
    Lead(
        "09:21",
        "The smoke test finished, but one export took 6.4 seconds. The second page received a temporary service error and succeeded on retry. The final list of IDs still matches the baseline.",
    ),
    User("Did it restart from the beginning?"),
    Lead(
        "09:24",
        "No. The trace shows four requests for three pages. Only the second page appears twice, and both attempts used the same cursor. No request exceeded its own timeout.",
    ),
    User("Can you compare that with 2.3 under the same conditions?"),
    Lead(
        "09:29",
        "I replayed the same response sequence against the old billing job. Both versions retried page two once and returned identical rows. The delay came from the retry wait that was already in 2.3.",
    ),
    Wake(&[Sample(
        Slack,
        "09:33",
        "Priya Rao in #sdk",
        "I checked the staged CSV against April’s ledger. All rows and totals match.",
    )]),
    Lead(
        "09:34",
        "Priya confirmed the staged export matches the ledger. The remaining question is whether the release notes cover every change to the public API.",
    ),
    User("Check direct imports too. We have scripts that rely on them."),
    Lead(
        "09:36",
        "I’ve asked the reviewer to compare public imports and signatures in both wheels.",
    ),
];
