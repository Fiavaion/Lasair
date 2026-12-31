//! The welcome (M6 AC4): what a new user sees over the demo patch the first
//! time Lasair starts, and again from Help > Welcome. It leads into the
//! first Learn quest, the examples, or the patch behind it. Not shown when
//! Lasair was started with a project, nor in shows and smoke runs.

use egui::{Context, RichText, Ui};

/// What the user chose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    /// The first Learn quest, in a new project.
    Quest,
    /// The Palette, which lists the examples.
    Examples,
    /// The demo patch (also Esc).
    Look,
}

/// Draws the welcome; `quest` is the first quest's title and minutes.
/// `Some` when the user chose, which closes it.
pub fn show(ctx: &Context, quest: (&str, u32)) -> Option<Choice> {
    let frame = egui::Frame::popup(&ctx.global_style()).inner_margin(20);
    let modal = egui::Modal::new(egui::Id::unique("lsr-welcome")).frame(frame);
    let modal = modal.show(ctx, |ui| {
        ui.set_width(430.0);
        contents(ui, quest)
    });
    let esc = modal.should_close().then_some(Choice::Look);
    modal.inner.or(esc)
}

fn contents(ui: &mut Ui, (title, minutes): (&str, u32)) -> Option<Choice> {
    ui.heading("Welcome to Lasair");
    ui.label("Lasair makes moving pictures from small nodes that you join with wires.");
    ui.add_space(12.0);
    let rows = [
        (
            Choice::Quest,
            format!("Start the lesson: {title}"),
            format!("About {minutes} minutes. Each step ticks itself when you have done it."),
        ),
        (
            Choice::Examples,
            "Look at the examples".to_owned(),
            "Finished projects to open and take apart.".to_owned(),
        ),
        (
            Choice::Look,
            "Look around".to_owned(),
            "The patch behind this window is a small demo. Change what you like.".to_owned(),
        ),
    ];
    let mut chosen = None;
    for (choice, label, about) in rows {
        let text = RichText::new(label).strong();
        let button = ui.add_sized([ui.available_width(), 30.0], egui::Button::new(text));
        // Enter starts the lesson; Tab and the arrows reach the others.
        if choice == Choice::Quest && ui.memory(|m| m.focused().is_none()) {
            button.request_focus();
        }
        if button.clicked() {
            chosen = Some(choice);
        }
        ui.weak(about);
        ui.add_space(8.0);
    }
    ui.separator();
    let keys = if cfg!(target_os = "macos") {
        "Cmd + and Cmd -"
    } else {
        "Ctrl + and Ctrl -"
    };
    ui.weak(format!(
        "{keys} make everything larger or smaller. Help > Welcome opens this again."
    ));
    chosen
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(ctx: &Context, events: Vec<egui::Event>) -> Option<Choice> {
        let input = egui::RawInput {
            events,
            ..Default::default()
        };
        let mut chosen = None;
        let mut out = ctx.run_ui(input, |ui| {
            chosen = show(ui.ctx(), ("Your first patch", 9));
        });
        out.textures_delta.clear();
        chosen
    }

    fn key(key: egui::Key) -> Vec<egui::Event> {
        [true, false]
            .map(|pressed| egui::Event::Key {
                key,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            })
            .to_vec()
    }

    /// Without a mouse: Enter starts the lesson, Esc leaves the demo patch,
    /// and nothing is chosen until then.
    #[test]
    fn enter_starts_the_lesson_and_esc_closes() {
        let ctx = Context::default();
        for _ in 0..3 {
            assert_eq!(frame(&ctx, vec![]), None);
        }
        assert_eq!(frame(&ctx, key(egui::Key::Enter)), Some(Choice::Quest));
        let ctx = Context::default();
        for _ in 0..3 {
            assert_eq!(frame(&ctx, vec![]), None);
        }
        assert_eq!(frame(&ctx, key(egui::Key::Escape)), Some(Choice::Look));
    }
}
