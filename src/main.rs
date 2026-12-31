//! The interface: the windows of the program and what is drawn in them. The
//! streaming itself is in `lib.rs`, a crate of its own in the same folder, and
//! code here reaches it as `marslight::`. `library.rs` is not that crate but the
//! main window with the user's computers. `player.rs` is one stream on screen,
//! and `players.rs` looks after all of them and shows them side by side.

mod assets;
mod elements;
// Only a player asks whether it has just left full screen.
#[cfg_attr(not(video_player), allow(dead_code))]
mod fullscreen;
mod library;
mod own_thread;
mod page_scroll;
#[cfg_attr(not(video_player), path = "player/stand_in.rs")]
mod player;
// Without a player nothing reaches the code that looks after the streams.
#[cfg_attr(not(video_player), allow(dead_code))]
mod players;
mod scene_images;
mod sound_output;
mod supported;
mod theme;

use gpui::{App, Application, TitlebarOptions, WindowOptions, prelude::*};
use library::{Library, Startup};
use marslight::{cli::CliCommand, config::AppConfig};

fn main() {
    let args: Vec<_> = std::env::args_os().collect();
    // Nobody reads the terminal output of a shortcut. Its window has to show
    // how the stream gets on, so it opens before the computer is contacted.
    let shortcut = args.get(1).is_some_and(|command| command == "stream")
        && marslight::platform::started_from_shortcut();
    let startup = match marslight::cli::parse_args(args) {
        Ok(None) => Startup::Library,
        Ok(Some(CliCommand::Stream(request))) if shortcut => Startup::Request(request),
        Err(error) if shortcut => Startup::Problem(error.to_string()),
        Ok(Some(command)) => match marslight::cli::run(command) {
            Ok(Some(target)) => Startup::Target(Box::new(target)),
            Ok(None) => return,
            Err(error) => {
                eprintln!("marslight: {error}");
                std::process::exit(1);
            }
        },
        Err(error) => {
            eprintln!("marslight: {error}");
            std::process::exit(2);
        }
    };
    #[cfg(target_os = "windows")]
    marslight::platform::detach_private_console();
    if let Some(path) = AppConfig::default_path() {
        marslight::logging::init(marslight::logging::directory(&path));
    }
    Application::new()
        .with_assets(assets::Assets)
        .run(move |cx: &mut App| {
            gpui_kit::init(cx);
            theme::configure_theme(cx);

            cx.open_window(
                WindowOptions {
                    titlebar: Some(TitlebarOptions {
                        title: Some("Marslight".into()),
                        ..Default::default()
                    }),
                    app_id: Some("com.marslight.client".into()),
                    ..library::window_options(cx)
                },
                move |window, cx| {
                    let view = cx.new(|cx| {
                        let mut library = Library::new(window, cx);
                        library.open_startup(startup, window, cx);
                        library.show_portable_warning();
                        library
                    });
                    cx.new(|cx| gpui_kit::Root::new(view.into(), window, cx))
                },
            )
            .expect("could not open the Marslight window");
            cx.activate(true);
        });
    // Under Linux this can turn the process into the new version.
    marslight::update::finish();
    marslight::logging::flush();
    #[cfg(target_os = "linux")]
    marslight::platform::exit_at_once();
}
