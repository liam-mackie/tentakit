//! Visual harness for the vendored `text_editor` line-number gutter.
//!
//! Runs a minimal editor over mixed content — short lines, blank lines and one
//! deliberately long line that wraps — with the gutter enabled, a monospace
//! font and a dark surface. Set `GUTTER_SHOT=/path.png` to capture the window
//! after the first frames and exit, mirroring the app's own screenshot hook.
//!
//! The crate is binary-only, so we pull the widget source in directly rather
//! than through a library target.
#[path = "../src/widget/text_editor.rs"]
mod text_editor;

use std::time::Duration;

use iced::widget::{container, text::LineHeight};
use iced::{
    Background, Border, Color, Element, Font, Length, Size, Subscription, Task, Theme, window,
};

use text_editor::{Action, Motion, Status, Style, TextEditor};

// Each line is self-labelling so the gutter number can be cross-checked against
// the text on the same row. Line 24 is long enough to wrap several times.
const SAMPLE: &str = "\
01  fn main() {
02      let greeting = \"hello, gutter\";
03
04      // a short comment
05      println!(\"{greeting}\");
06
07      let numbers = [1, 2, 3, 4, 5, 6, 7, 8];
08      let total: i32 = numbers.iter().sum();
09
10      // blank lines above and below get their own numbers
11
12      let flags = Flags { verbose: true, retries: 3 };
13      run(flags);
14
15      // short
16      let a = 1;
17      let b = 2;
18      let c = a + b;
19
20      // wrapped continuation rows must NOT get a number
21      let path = \"crates/app/src/widget\";
22      let name = \"text_editor.rs\";
23
24      let note = \"this is a deliberately very long single line of text with no early newline so that it wraps across several visual rows inside the editor viewport, letting us confirm the gutter numbers only the first visual row and leaves the wrapped continuations blank\";
25
26      let x = 10;
27      let y = 20;
28      let z = x * y + 42;
29
30      // the caret rests on the next line
31      let here = true;
32      let done = !here;
33
34      for n in 0..numbers.len() {
35          println!(\"{n}\");
36      }
37
38      // end of sample
39      return;
40  }
";

fn main() -> iced::Result {
    iced::application(App::new, App::update, App::view)
        .title("gutter")
        .subscription(App::subscription)
        .theme(App::theme)
        .window(window::Settings {
            size: Size::new(560.0, 380.0),
            ..window::Settings::default()
        })
        .run()
}

struct App {
    content: text_editor::Content,
    shot_path: Option<String>,
    shot_countdown: u8,
    shot_fired: bool,
}

#[derive(Debug, Clone)]
enum Message {
    Edit(Action),
    Tick,
    ShotDone,
}

impl App {
    fn new() -> (Self, Task<Message>) {
        let mut content = text_editor::Content::with_text(SAMPLE);
        // Drive the caret down the document so the buffer scrolls: this proves
        // the numbers still line up when the top line isn't line 1, and it puts
        // the current-line highlight on a visible row.
        for _ in 0..30 {
            content.perform(Action::Move(Motion::Down));
        }
        // `GUTTER_SELECT=1` selects the whole buffer. The selection rectangles
        // are drawn from the editor's own row geometry, independent of the
        // gutter's `layout_runs` placement — if the numbers land on each row's
        // rectangle, the two agree and alignment is proven.
        if std::env::var("GUTTER_SELECT").is_ok() {
            content.perform(Action::SelectAll);
        }

        (
            Self {
                content,
                shot_path: std::env::var("GUTTER_SHOT").ok(),
                shot_countdown: 25,
                shot_fired: false,
            },
            // Focus the editor so the caret, current-line band and any selection
            // render — the editor is the only focusable widget here.
            iced::widget::operation::focus_next(),
        )
    }

    fn theme(&self) -> Theme {
        Theme::Dark
    }

    fn subscription(&self) -> Subscription<Message> {
        if self.shot_path.is_some() && !self.shot_fired {
            iced::time::every(Duration::from_millis(120)).map(|_| Message::Tick)
        } else {
            Subscription::none()
        }
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Edit(action) => {
                self.content.perform(action);
                Task::none()
            }
            Message::Tick => self.maybe_shoot().unwrap_or_else(Task::none),
            Message::ShotDone => std::process::exit(0),
        }
    }

    fn maybe_shoot(&mut self) -> Option<Task<Message>> {
        if self.shot_fired {
            return None;
        }
        let path = self.shot_path.clone()?;
        if self.shot_countdown > 0 {
            self.shot_countdown -= 1;
            return None;
        }
        self.shot_fired = true;
        Some(window::latest().and_then(window::screenshot).map(move |shot| {
            save_png(&path, &shot);
            Message::ShotDone
        }))
    }

    fn view(&self) -> Element<'_, Message> {
        let editor = TextEditor::new(&self.content)
            .on_action(Message::Edit)
            .line_numbers(true)
            .font(Font::MONOSPACE)
            .size(13.5)
            .line_height(LineHeight::Relative(1.4))
            .padding(12)
            .height(Length::Fill)
            .style(gutter_style);

        container(editor)
            .width(Length::Fill)
            .height(Length::Fill)
            .padding(16)
            .style(|_| container::Style {
                background: Some(Background::Color(Color::from_rgb8(0x0b, 0x0d, 0x10))),
                ..container::Style::default()
            })
            .into()
    }
}

fn rgb(r: u8, g: u8, b: u8) -> Color {
    Color::from_rgb8(r, g, b)
}

/// A deliberately high-contrast dark style so the gutter, its current-line
/// number and the current-line band are all obvious in the capture.
fn gutter_style(_theme: &Theme, _status: Status) -> Style {
    Style {
        background: Background::Color(rgb(0x14, 0x17, 0x1c)),
        border: Border {
            color: rgb(0x2a, 0x2f, 0x37),
            width: 1.0,
            radius: 10.0.into(),
        },
        placeholder: rgb(0x62, 0x69, 0x73),
        value: rgb(0xe6, 0xe9, 0xee),
        selection: Color { a: 0.30, ..rgb(0x3b, 0x82, 0xf6) },
        gutter_background: Some(Background::Color(rgb(0x0f, 0x12, 0x16))),
        gutter_text: rgb(0x4c, 0x53, 0x5d),
        gutter_text_current: rgb(0xe6, 0xe9, 0xee),
        current_line: Some(Color { a: 0.55, ..rgb(0x1c, 0x20, 0x27) }),
    }
}

fn save_png(path: &str, shot: &window::Screenshot) {
    let file = match std::fs::File::create(path) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("gutter: screenshot create failed: {e}");
            return;
        }
    };
    let mut encoder =
        png::Encoder::new(std::io::BufWriter::new(file), shot.size.width, shot.size.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    match encoder.write_header() {
        Ok(mut writer) => match writer.write_image_data(&shot.rgba) {
            Ok(()) => eprintln!(
                "gutter: wrote screenshot {path} ({}x{})",
                shot.size.width, shot.size.height
            ),
            Err(e) => eprintln!("gutter: screenshot encode failed: {e}"),
        },
        Err(e) => eprintln!("gutter: screenshot header failed: {e}"),
    }
}
