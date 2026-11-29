# felis-render-wgpu

The wgpu renderer of [felis](https://github.com/felis-terminal/felis), a daemon-backed terminal emulator for persistent
sessions and headless control: the pipeline, instance encoding, the glyph and image atlas textures and the decoration
shader.

It draws into a window surface or into a texture the caller samples, on a device felis requests or one the caller
already holds. Its API names `wgpu` types and re-exports the crate, so a caller uses the same `wgpu` major.
