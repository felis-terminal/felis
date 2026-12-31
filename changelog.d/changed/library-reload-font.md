- **Library**: `felis-render-wgpu`'s `Renderer::reload_font` takes the old and the new `RendererConfig` and applies
  every font setting that changed, discovering faces again only when needed. `RendererConfig::same_fonts` compares the
  fonts of two configs apart from the size.
