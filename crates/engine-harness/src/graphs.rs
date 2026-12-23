//! Self-contained HTML generator for the engine's World + Render + GPU + RHI system graph viewer.

use serde_json::Value;

/// Embed serialized frame graph JSON safely inside the standalone interactive HTML template.
pub fn render_html(data: &Value) -> String {
    // Names may be supplied by an untrusted scene package.
    include_str!("graphs.html").replace("/*FRAME_DATA*/", &data.to_string().replace('<', r"\u003c"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn embedded_scene_label_cannot_end_the_json_element() {
        let page = super::render_html(&serde_json::json!({"scene":"</script><i>label"}));
        assert!(!page.contains("</script><i>label"));
        assert!(page.contains(r"\u003c/script>"));
    }
}
