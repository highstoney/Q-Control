# Third-party components

Original Q-Control source is MIT-licensed. Rust crates are separately licensed
as declared by their authors, with exact versions pinned in Cargo.lock.
Q-Control uses eframe/egui, libc, serde/serde_json, zbus and async-io;
tempfile is used in tests. See [the dependency inventory](docs/DEPENDENCIES.md).
The source release does not vendor those crates or distribute their compiled
binaries. A binary redistributor must retain all applicable dependency notices,
including licenses for the default embedded fonts (OFL and Ubuntu Font License).
No Corsair software, firmware, or branding assets are included.
