#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::todo)
)]

use clap::Parser;

#[derive(Parser)]
#[command(name = "thumblib", version, about = "ThumbLib visual asset manager")]
struct Args {}

fn main() {
    Args::parse();
}

#[cfg(test)]
mod tests {
    use egui::{Context, Id, Pos2, RawInput, Rect, Shape, vec2};
    use egui_ltreeview::TreeView;

    #[test]
    fn lays_out_two_folder_levels_on_patched_egui() {
        assert!(matches!(
            eframe::NativeOptions::default().renderer,
            eframe::Renderer::Wgpu
        ));

        let mut output = Context::default().run_ui(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(320.0, 240.0))),
                ..Default::default()
            },
            |ui| {
                TreeView::new(Id::unique("folders")).show(ui, |tree| {
                    tree.dir(0, "Library");
                    tree.dir(1, "Thumbnails");
                    tree.close_dir();
                    tree.close_dir();
                });
            },
        );

        // The test inspects paint commands without a GPU texture manager.
        output.textures_delta.clear();

        let label_position = |label| {
            output.shapes.iter().find_map(|shape| match &shape.shape {
                Shape::Text(text) if text.galley.job.text == label => Some(text.pos),
                _ => None,
            })
        };
        let root = label_position("Library").expect("the root folder should be painted");
        let child = label_position("Thumbnails").expect("the child folder should be painted");
        assert!(child.x > root.x && child.y > root.y);
    }
}
