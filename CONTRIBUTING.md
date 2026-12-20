# Contributing to ls3c

Thank you for considering contributing to **ls3c**!

## Development Setup

1. Ensure you have a recent stable Rust toolchain installed (`rustup update`).
2. Clone the repository and run the test suite:
   ```sh
   cargo test
   ```

## Code Quality Checks

Before opening a pull request, please ensure all checks pass cleanly:

```sh
cargo fmt -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test
```

## Guidelines

- Keep modules small, focused, and easy to follow.
- Prefer flat control flow (`?`, `let ... else`, and early returns).
- Keep the frontend self-contained in `static/` with zero external runtime dependencies.
- Document any new environment variables in `.env.example` and `README.md`.

## License

By contributing, you agree that your contributions will be licensed under the [MIT License](LICENSE).
