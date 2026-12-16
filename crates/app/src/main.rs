//! `armageddon`: the app. `armageddon --fixture fixtures/app/inbox.json` draws a saved snapshot.

use armageddon::app::{self, Args, Launch};

fn main() {
    let args = match Args::parse(std::env::args().skip(1)) {
        Ok(args) => args,
        Err(e) => {
            eprintln!("armageddon: {e:#}");
            std::process::exit(2);
        }
    };
    // A fixture is an argument: checked here, before anything starts.
    let launch = match Launch::new(args) {
        Ok(launch) => launch,
        Err(e) => {
            eprintln!("armageddon: {e}");
            std::process::exit(2);
        }
    };
    let application = gpui_platform::application().with_assets(armageddon::assets::Assets);
    application.on_reopen(app::reopen_main);
    application.run(move |cx| {
        if let Err(e) = app::start(launch, cx) {
            eprintln!("armageddon: {e:#}");
            app::fail();
        }
    });
}
