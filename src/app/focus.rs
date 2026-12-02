use eframe::egui::{self, Context, Id};

pub(super) struct ViewportFocus;

impl egui::Plugin for ViewportFocus {
    fn debug_name(&self) -> &'static str {
        "Viewport focus"
    }

    fn output_hook(&mut self, _: &Context, output: &mut egui::FullOutput) {
        if let Some(update) = &mut output.platform_output.accesskit_update
            && let Some(tree) = &update.tree
            && update.focus != tree.root
            && !update.nodes.iter().any(|(id, _)| *id == update.focus)
        {
            update.focus = tree.root;
        }
    }
}

pub(super) fn restore(ctx: &Context, owner: Id, previous: Option<Id>) {
    let target = previous.and_then(|id| ctx.read_response(id)).filter(|r| {
        r.enabled() && r.sense.is_focusable() && ctx.memory(|m| m.allows_interaction(r.layer_id))
    });
    if let Some(target) = target {
        target.request_focus();
    } else {
        ctx.memory_mut(|m| m.surrender_focus(owner));
    }
}

pub(super) fn restore_menu(ctx: &Context, id: Id, previous: Option<Id>) {
    let owner = id.with("input");
    if ctx.memory(|m| m.has_focus(owner)) {
        restore(ctx, owner, previous);
    }
}
