# hilera

Read `README.md` for the use, the files and the configuration of the tool.

## Work tracking

- Linear project: https://linear.app/fslzrr/project/hilera-ad2f51e19e79/overview
- Linear holds all issues for this tool. The issue key has the prefix `FER`.
- The team `FER` also holds other projects. If you create an issue for this tool, set its project to `hilera`.

## Heavy commands

Run each heavy `cargo` command of this repository through the queue, for example a build, `cargo clippy` or `cargo test`:

```sh
hilera "<ticket and purpose>" cargo test --workspace --locked --no-fail-fast
```
