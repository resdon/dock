#[path = "shared/status_widget.rs"]
mod status_widget;

fn main() -> anyhow::Result<()> {
    status_widget::run(status_widget::StatusWidgetKind::ConnectedDevices)
}
