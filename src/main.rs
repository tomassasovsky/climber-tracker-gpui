//! Climber Tracker: follows a climber through a clip and exports a smooth crop.

#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(feature = "demo")]
mod demo;
mod painter;
mod player;
mod queue;
mod speaker;
mod studio;
mod view;
#[cfg(test)]
mod window_tests;

use gpui::{
    Action, App, Entity, KeyBinding, Menu, MenuItem, QuitMode, Window, WindowBounds, WindowOptions,
    actions, prelude::*, px, size,
};
use std::path::PathBuf;
use studio::{Studio, default_data};

actions!(climber, [Open, Track, Export, Quit]);

fn bind_keys(cx: &mut App) {
    let keys: [(&str, Box<dyn Action>); 4] = [
        ("o", Box::new(Open)),
        ("t", Box::new(Track)),
        ("e", Box::new(Export)),
        ("q", Box::new(Quit)),
    ];
    // "secondary" is Command on a Mac and Ctrl elsewhere.
    let keys = keys.map(|(key, action)| {
        KeyBinding::load(&format!("secondary-{key}"), action, None, false, None, cx)
            .expect("a valid shortcut")
    });
    cx.bind_keys(keys);
}

fn open_studio(
    data: PathBuf,
    file: Option<PathBuf>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<Studio> {
    let studio = cx.new(|cx| {
        let mut studio = Studio::new(data, cx);
        if let Some(file) = &file {
            studio.open(file)
        }
        studio
    });
    window.focus(&studio.read(cx).focus.clone(), cx);
    studio
}

fn main() {
    env_logger::init();
    let file = std::env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .filter(|f| f.is_file());
    #[cfg(feature = "demo")]
    if let Ok(script) = std::env::var("DEMO") {
        return demo::run(&script, file);
    }
    gpui_platform::application().run(move |cx: &mut App| {
        cx.set_quit_mode(QuitMode::LastWindowClosed);
        bind_keys(cx);
        cx.set_menus([
            Menu::new("Climber Tracker").items([MenuItem::action("Quit Climber Tracker", Quit)]),
            Menu::new("File").items([
                MenuItem::action("Open Video…", Open),
                MenuItem::separator(),
                MenuItem::action("Export…", Export),
            ]),
            Menu::new("Track").items([MenuItem::action("Follow the Selected Climber", Track)]),
        ]);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::centered(None, size(px(1280.), px(860.)), cx)),
            window_min_size: Some(size(px(900.), px(560.))),
            focus: true,
            app_id: Some("climber-tracker".into()),
            ..Default::default()
        };
        let window = cx.open_window(options, move |window, cx| {
            let studio = open_studio(default_data(), file, window, cx);
            let queue = studio.read(cx).queue.clone();
            cx.subscribe(&queue, |_, event, cx| {
                if let queue::Event::AllDone(file) = event {
                    cx.reveal_path(file)
                }
            })
            .detach();
            let asked = studio.clone();
            window.on_window_should_close(cx, move |window, cx| {
                asked.update(cx, |s, cx| s.may_quit(window, cx))
            });
            studio
        });
        cx.spawn(async move |cx| {
            let window = window.await;
            cx.update(|cx| match window {
                Ok(window) => {
                    cx.on_action(move |_: &Quit, cx| {
                        let may =
                            window.update(cx, |studio, window, cx| studio.may_quit(window, cx));
                        if may.unwrap_or(true) {
                            cx.quit()
                        }
                    });
                    cx.activate(true);
                }
                Err(error) => {
                    log::error!("could not open a window: {error}");
                    cx.quit()
                }
            });
        })
        .detach();
    });
}
