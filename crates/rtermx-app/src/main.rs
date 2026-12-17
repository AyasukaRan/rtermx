use gpui::{
    App, AppContext, Bounds, QuitMode, TitlebarOptions, WindowBounds, WindowOptions, px, size,
};
use rtermx_app::RtermxApp;

fn main() {
    gpui_platform::application()
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(|cx: &mut App| {
            let bounds = Bounds::centered(None, size(px(1260.0), px(780.0)), cx);
            cx.spawn(async move |cx| {
                let options = WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    titlebar: Some(TitlebarOptions {
                        title: Some("rtermx".into()),
                        ..Default::default()
                    }),
                    ..Default::default()
                };
                if let Err(err) = cx
                    .open_window(options, |_, cx| cx.new(RtermxApp::load_default))
                    .await
                {
                    eprintln!("failed to open rtermx GPUI window: {err:#}");
                }
            })
            .detach();
            cx.activate(true);
        });
}
