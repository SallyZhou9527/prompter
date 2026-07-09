# Contributing

Thanks for taking the time to improve Prompter.

## Development Flow

1. Fork the repository and create a feature branch.
2. Install dependencies with `npm install`.
3. Install local ASR assets as described in `README.md` when working on speech features.
4. Make focused changes with clear commit messages.
5. Run the relevant checks before opening a pull request.

Recommended checks:

```powershell
npm run build
cargo test --manifest-path src-tauri\Cargo.toml
```

## Pull Requests

Please include:

- What changed.
- Why the change is needed.
- How it was tested.
- Any limitations or follow-up work.

Keep generated files, local models, logs, and build outputs out of commits.

## Coding Style

- Follow the existing React and Rust patterns in the codebase.
- Keep user-facing text concise and practical.
- Prefer local-first behavior and avoid adding hosted services unless there is a clear reason.
