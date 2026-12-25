//! `zeno input`: a mouse and a keyboard for a headless Zeno, which has neither.

use clap::Subcommand;
use zeno_core::input::{Chord, Modifiers};
use zeno_proto::{InputPoint, Request, request, send_input};

#[derive(Debug, Clone, Subcommand)]
pub(crate) enum Command {
    /// Click at a point, and print what a menu that opened holds
    Click {
        #[command(flatten)]
        at: Point,
        /// The button to press
        #[arg(long, value_enum, default_value_t = Button::Left)]
        button: Button,
        /// How many times in a row: 2 for a double click
        #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u32).range(1..=3))]
        count: u32,
        /// Modifier keys to hold: cmd+shift
        #[arg(long, value_name = "KEYS", value_parser = modifiers)]
        mods: Option<Modifiers>,
    },

    /// Press the left button at one point, move to another, and let go
    Drag {
        #[command(flatten)]
        from: Point,
        #[arg(value_name = "TO_X", allow_negative_numbers = true)]
        to_x: f64,
        #[arg(value_name = "TO_Y", allow_negative_numbers = true)]
        to_y: f64,
        /// How many moves to make on the way
        #[arg(long, default_value_t = 10, value_parser = clap::value_parser!(u32).range(2..=200))]
        steps: u32,
        /// Modifier keys to hold: cmd+shift
        #[arg(long, value_name = "KEYS", value_parser = modifiers)]
        mods: Option<Modifiers>,
    },

    /// Move the pointer to a point, for what shows only under it
    Move {
        #[command(flatten)]
        at: Point,
    },

    /// Scroll what is under a point
    Scroll {
        #[command(flatten)]
        at: Point,
        /// Points to scroll: negative for further down
        #[arg(
            long,
            default_value_t = 0.0,
            allow_negative_numbers = true,
            required_unless_present = "dx"
        )]
        dy: f64,
        /// Points to scroll sideways: negative for further right
        #[arg(long, default_value_t = 0.0, allow_negative_numbers = true)]
        dx: f64,
        /// Modifier keys to hold: cmd+shift
        #[arg(long, value_name = "KEYS", value_parser = modifiers)]
        mods: Option<Modifiers>,
    },

    /// Press a chord, spelled as in config.toml: cmd+shift+p
    Key {
        #[arg(value_parser = Chord::parse)]
        chord: Chord,
    },

    /// Type text into whatever has the keyboard
    Type {
        #[arg(allow_hyphen_values = true)]
        text: String,
    },

    /// Choose an item by its title from the open menu, or from the menu bar when none is open
    Menu {
        /// The title, or a path to one in a submenu: "Window > Conversations"
        item: String,
    },
}

/// Points from the window's top left corner.
#[derive(Debug, Clone, Copy, clap::Args)]
pub(crate) struct Point {
    x: f64,
    y: f64,
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
pub(crate) enum Button {
    Left,
    Right,
    Middle,
}

fn modifiers(spelled: &str) -> Result<Modifiers, String> {
    // A chord needs a key, and any will do.
    let chord = Chord::parse(&format!("{spelled}+a"));
    chord.map(|chord| chord.modifiers).map_err(|_| {
        format!("`{spelled}` is not modifier keys. Join them with +: cmd, shift, option, ctrl")
    })
}

fn names(modifiers: Option<Modifiers>) -> Vec<String> {
    modifiers.unwrap_or_default().names().into_iter().map(str::to_owned).collect()
}

pub(crate) fn request(command: &Command) -> Request {
    let point = |at: &Point| Some(InputPoint { x: at.x, y: at.y });
    let input = match command {
        Command::Click { at, button, count, mods } => {
            send_input::Input::Click(zeno_proto::InputClick {
                at: point(at),
                button: match button {
                    Button::Left => zeno_proto::InputButton::Left,
                    Button::Right => zeno_proto::InputButton::Right,
                    Button::Middle => zeno_proto::InputButton::Middle,
                }
                .into(),
                count: *count,
                modifiers: names(*mods),
            })
        }
        Command::Drag { from, to_x, to_y, steps, mods } => {
            send_input::Input::Drag(zeno_proto::InputDrag {
                from: point(from),
                to: Some(InputPoint { x: *to_x, y: *to_y }),
                steps: *steps,
                modifiers: names(*mods),
            })
        }
        Command::Move { at } => send_input::Input::Move(zeno_proto::InputMove { at: point(at) }),
        Command::Scroll { at, dy, dx, mods } => {
            send_input::Input::Scroll(zeno_proto::InputScroll {
                at: point(at),
                dx: *dx,
                dy: *dy,
                modifiers: names(*mods),
            })
        }
        Command::Key { chord } => send_input::Input::Key(zeno_proto::InputKey {
            key: chord.key.as_str().to_owned(),
            modifiers: names(Some(chord.modifiers)),
        }),
        Command::Type { text } => send_input::Input::Text(text.clone()),
        Command::Menu { item } => send_input::Input::MenuItem(item.clone()),
    };
    Request::new(request::Payload::SendInput(zeno_proto::SendInput { input: Some(input) }))
}
