use rtermx_app::{RtermxApp, window_options};

fn main() -> Result<(), cpui::Error> {
    let app = RtermxApp::load_default();
    cpui::run(window_options(), app)
}
