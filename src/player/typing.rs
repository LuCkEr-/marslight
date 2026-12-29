//! Typing the text of the local clipboard on the host.

use super::Player;
use gpui::{Context, Task};
use marslight::{input::InputEvent, keymap::HeldKeys, protocol::StreamSettings};
use std::time::Duration;

/// Sixteen seconds of typing. More would block the keyboard for too long, and
/// a file is better copied as one.
const LIMIT: usize = 2_000;
/// About a second of typing. Less is over before anyone has read about it.
const LONG: usize = 120;
/// How long the program that owns the clipboard may take to hand it over.
/// Nobody expects the text any more after that.
const PATIENCE: Duration = Duration::from_secs(1);

const NO_TEXT: &str = "The clipboard has no text to type.";
const NO_ANSWER: &str = "The clipboard did not answer in time. Nothing was typed.";
/// Shown while a long text is on its way.
pub(super) const IN_PROGRESS: &str =
    "Typing the clipboard. Keys and clicks wait. Ctrl + Alt + Shift + V stops it.";

/// A clipboard on its way to the host.
#[derive(Default)]
pub(super) struct Typing {
    /// Waits for the program that owns the clipboard. Dropping it gives up.
    reading: Option<Task<()>>,
    /// Takes long enough to say so.
    pub(super) long: bool,
}

/// What the keyboard of the host can type of a text.
#[derive(Debug, PartialEq, Eq)]
struct Typable {
    text: String,
    cut: bool,
    skipped: bool,
}

impl Typable {
    fn new(clipboard: &str) -> Self {
        // Every kind of line break is one press of Enter.
        let lines = clipboard.replace("\r\n", "\n").replace('\r', "\n");
        // Control characters would act as shortcuts. The replacement character
        // stands for something that was not valid text in the first place.
        let typable = |character: &char| {
            matches!(character, '\n' | '\t')
                || !character.is_control() && *character != char::REPLACEMENT_CHARACTER
        };
        let mut characters = lines.chars().filter(typable);
        Self {
            text: characters.by_ref().take(LIMIT).collect(),
            cut: characters.next().is_some(),
            skipped: !lines.chars().all(|character| typable(&character)),
        }
    }

    /// What the user has to know, because the host does not show it.
    fn notice(&self) -> Option<&'static str> {
        if self.cut {
            Some("Only the first 2,000 characters of the clipboard are typed.")
        } else if self.skipped {
            Some("Some characters in the clipboard cannot be typed and were left out.")
        } else {
            None
        }
    }
}

/// Why nothing can be typed now, whatever the clipboard holds.
fn refusal(settings: &StreamSettings, streaming: bool) -> Option<&'static str> {
    if !settings.enable_keyboard {
        Some("Nothing was typed. Keyboard input is off in Preferences.")
    } else if !streaming {
        Some("The clipboard can be typed while streaming")
    } else {
        None
    }
}

/// What goes to the host for a clipboard.
#[derive(Debug)]
struct Order {
    /// The keys that are down there and would turn the text into shortcuts.
    /// The keys of our own shortcut usually are.
    releases: Vec<InputEvent>,
    text: String,
    notice: Option<&'static str>,
}

/// Fails with what the user has to know. No key is released then.
fn order<E>(
    settings: &StreamSettings,
    streaming: bool,
    clipboard: Result<Option<String>, E>,
    keys: &mut HeldKeys,
) -> Result<Order, &'static str> {
    if let Some(reason) = refusal(settings, streaming) {
        return Err(reason);
    }
    let clipboard = clipboard.map_err(|_| NO_ANSWER)?;
    let typable = Typable::new(&clipboard.unwrap_or_default());
    if typable.text.is_empty() {
        return Err(NO_TEXT);
    }
    Ok(Order {
        releases: keys.lift(),
        notice: typable.notice(),
        text: typable.text,
    })
}

impl Player {
    /// The only place that reads the clipboard. The text goes nowhere but to
    /// the host, so it must not end up in a message or in the log.
    pub(super) fn type_clipboard(&mut self, cx: &mut Context<Self>) {
        self.notice = self.start_typing(cx).map(str::to_owned);
        cx.notify();
    }

    /// Returns what the user has to know about it.
    fn start_typing(&mut self, cx: &mut Context<Self>) -> Option<&'static str> {
        let refused = refusal(&self.settings, self.has_input);
        if refused.is_some() {
            return refused;
        }
        if self.remote_stream()?.stop_typing() {
            return Some("Typing stopped.");
        }
        let clipboard = cx.read_clipboard_text(PATIENCE);
        self.typing.reading = Some(cx.spawn(async move |view, cx| {
            let clipboard = clipboard.await;
            let _ = view.update(cx, |player, cx| {
                player.typing.reading = None;
                if let Some(notice) = player.type_text(clipboard) {
                    player.notice = Some(notice.to_owned());
                }
                cx.notify();
            });
        }));
        None
    }

    fn type_text<E>(&mut self, clipboard: Result<Option<String>, E>) -> Option<&'static str> {
        let streaming = self.has_input;
        let order = match order(&self.settings, streaming, clipboard, &mut self.held_keys) {
            Ok(order) => order,
            Err(reason) => return Some(reason),
        };
        let long = order.text.chars().count() > LONG;
        let stream = self.remote_stream()?;
        if stream.type_text(order.releases, order.text).is_err() {
            // The releases did not go out either.
            stream.release_input();
            return Some("The host does not accept input at the moment. Nothing was typed.");
        }
        self.typing.long = long;
        order.notice
    }

    /// Call for a new key or click. The text would come out behind it, and
    /// maybe in another place.
    pub(super) fn give_up_reading(&mut self) {
        if self.typing.reading.take().is_some() {
            self.notice = Some(NO_ANSWER.into());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use marslight::{input::ButtonAction, keymap::HostKey};

    fn typed(clipboard: &str) -> (String, Option<&'static str>) {
        let typable = Typable::new(clipboard);
        let notice = typable.notice();
        (typable.text, notice)
    }

    #[test]
    fn every_line_break_becomes_one_press_of_enter() {
        for clipboard in ["a\r\nb\r\n\r\nc", "a\nb\n\nc", "a\rb\r\rc"] {
            assert_eq!(typed(clipboard), ("a\nb\n\nc".to_owned(), None));
        }
    }

    #[test]
    fn letters_of_every_alphabet_and_emoji_are_typed_as_they_are() {
        let text = "\tpäß 日本 \u{1f600} e\u{301} \u{200d}";
        assert_eq!(typed(text), (text.to_owned(), None));
    }

    #[test]
    fn control_characters_and_broken_text_are_left_out_with_a_word_about_it() {
        let (text, notice) = typed("a\u{3}b\u{1b}[2Jc\0d\u{7f}\u{9b}e\u{fffd}");
        assert_eq!(text, "ab[2Jcde");
        assert!(notice.unwrap().contains("left out"));
    }

    fn clipboard(text: &str) -> Result<Option<String>, ()> {
        Ok(Some(text.to_owned()))
    }

    /// Ctrl, Alt and Shift, as the host learned about them.
    fn shortcut_keys() -> HeldKeys {
        let mut keys = HeldKeys::default();
        for code in [29, 56, 42] {
            let key = HostKey::from_physical(code).unwrap();
            assert!(keys.press(key, 0).is_some());
        }
        keys
    }

    #[test]
    fn no_key_of_the_shortcut_is_down_on_the_host_when_the_text_arrives() {
        let mut keys = shortcut_keys();
        let settings = StreamSettings::default();
        let order = order(&settings, true, clipboard("a\r\nb"), &mut keys).unwrap();
        let released = order.releases.iter().map(|input| match input {
            InputEvent::Keyboard(key) => (key.key_code, key.action),
            input => panic!("unexpected {input:?}"),
        });
        assert_eq!(
            released.collect::<Vec<_>>(),
            [0xa4, 0xa0, 0xa2].map(|code| (code, ButtonAction::Release))
        );
        assert_eq!((order.text.as_str(), order.notice), ("a\nb", None));
        // The user still has to let go, and the host knows that already.
        assert_eq!(keys.lift(), []);
    }

    #[test]
    fn a_clipboard_that_cannot_be_typed_changes_nothing_on_the_host() {
        let on = StreamSettings::default();
        let off = StreamSettings {
            enable_keyboard: false,
            ..on
        };
        for (settings, streaming, clipboard, reason) in [
            (&off, true, clipboard("text"), "Keyboard input is off"),
            (&on, false, clipboard("text"), "while streaming"),
            (&on, true, clipboard(""), NO_TEXT),
            (&on, true, clipboard("\0"), NO_TEXT),
            (&on, true, clipboard("\u{fffd}\u{1b}"), NO_TEXT),
            (&on, true, Ok(None), NO_TEXT),
            (&on, true, Err(()), NO_ANSWER),
        ] {
            let mut keys = shortcut_keys();
            let refused = order(settings, streaming, clipboard, &mut keys).unwrap_err();
            assert!(refused.contains(reason), "{refused}");
            assert_eq!(keys.lift().len(), 3, "{refused}");
        }
    }

    #[test]
    fn a_long_text_ends_between_two_characters_and_says_so() {
        let exact = "\u{1f600}".repeat(LIMIT);
        assert_eq!(typed(&exact), (exact.clone(), None));
        let (text, notice) = typed(&format!("{exact}\u{1f600}"));
        assert_eq!(text, exact);
        assert!(notice.unwrap().contains("first 2,000 characters"));
        // Two characters for one line break count as one.
        let lines = "\r\n".repeat(LIMIT);
        assert_eq!(typed(&lines), ("\n".repeat(LIMIT), None));
    }

    #[test]
    fn messages_never_quote_the_clipboard() {
        let secret = "correct horse\u{1b} battery staple".repeat(LIMIT);
        assert!(!typed(&secret).1.unwrap().contains("horse"));
    }
}
