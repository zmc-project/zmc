`.lscode.json` lies in the project root and lists everything lscode indexes. The client writes it; lscode only reads it.

```json
{
  "version": 1,
  "rust":    { "cargo": "Cargo.toml", "vendored": false },
  "cxx":     { "compdb": "build/compile_commands.json" },
  "text":    { "files": ["doc/**/*.md", "*.txt"] },
  "exclude": ["third_party/**"]
}
```

| Key | Required | Meaning |
|---|---|---|
| `version` | yes | format version; now `1` |
| `rust.cargo` | for Rust | `Cargo.toml` of the workspace or crate |
| `rust.vendored` | no, `false` | index vendored libraries too (longer) |
| `cxx.compdb` | for C/C++ | compdb (`compile_commands.json`) with the compile command of each file |
| `text.files` | for text | file patterns for text completion (Markdown, any text) |
| `exclude` | no | file patterns no language indexes |

- A language missing from the description is not indexed.
- Paths and patterns are relative to the root; an absolute path is allowed too (compdb of a build directory outside the root). Patterns work as in `.gitignore`: `*` within a directory, `**` at any depth.
- compdb for C/C++: CMake — `-DCMAKE_EXPORT_COMPILE_COMMANDS=ON`; Meson writes it in the build directory; Autotools, a hand-written Makefile, a script — `bear -- <build command>`. A compdb from GCC works as is.
- `python`, `bash`, `html` are not supported yet: such a key is an error.
- lscode reports description errors in the answer to a reindex request: no file, not JSON, unknown key, wrong type, no language, a path that does not exist, patterns that match no file.
