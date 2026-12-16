//! `armageddon`: the app. `armageddon --fixture fixtures/app/inbox.json` draws a saved snapshot.

use armageddon::app::{self, Args};

fn main() {
    let args = match Args::parse(std::env::args().skip(1)) {
        Ok(args) => args,
        Err(e) => {
            eprintln!("armageddon: {e:#}");
            std::process::exit(2);
        }
    };
    gpui_platform::application()
        .with_assets(armageddon::assets::Assets)
        .run(move |cx| {
            if let Err(e) = app::start(args, cx) {
                eprintln!("armageddon: {e:#}");
                cx.quit();
            }
        });
}
