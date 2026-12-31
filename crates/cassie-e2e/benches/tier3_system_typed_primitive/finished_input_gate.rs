pub(super) fn is_selected_child(
    marker: Option<&str>,
    named_dispatch: impl FnOnce() -> bool,
) -> bool {
    marker == Some("1") && named_dispatch()
}
