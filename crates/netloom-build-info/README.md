# `netloom-build-info`

Zero-dependency leaf workspace crate providing compile-time build identity (`DISPLAY_VERSION`: `"<version> (<short_sha>)"` or `"<version>"` outside git) shared by `netloom-cli` and `netloom-gui`.

Keeping `build.rs` in this leaf crate instead of `netloom-core` ensures that `git commit` and branch switches never invalidate `netloom-core`'s build cache.
