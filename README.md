# Miker

A MICro KERnel OS for me to study.

## How to Build

1. Configure [miker.toml](miker.toml).
    - [miker.example.toml](miker.example.toml) is usable.
2. Run `cargo xtask build` or `cargo xtask image`

## Attatch RNG device

- On x64
    - `-device virtio-rng-pci`
- On aarch64
    - `-device virtio-rng-device`
