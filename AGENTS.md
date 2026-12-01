# Working on guactun

Conventions of this repository, gathered from the code and from review feedback. Follow
them when writing or moving code; when the surrounding code does something else, match
the surrounding code.

## Workflow

- In a design discussion, a stated preference ("I prefer X") is not a go-ahead: record the
  decision and wait for an explicit "go" before editing files.
- Never block in asynchronous code. A future must only ever wait on something that wakes it:
  file accesses and anything else that may take a while go through `spawn_blocking`.
- The API is asynchronous only, with no blocking twin of its functions.
- No `Co-Authored-By` trailer in commit messages. Messages are short English sentences,
  capitalized, without a conventional-commit prefix ("Add the token cache").
- Nothing in this repository is formatted by `rustfmt`: format by hand, as below, and
  never run `cargo fmt` over a file.
- The versions of the dependencies are set once, in `[workspace.dependencies]` of the root
  `Cargo.toml`, and a crate only says which features it uses.

## Formatting

- **Imports**: grouped as `std`, external crates, `crate::`, then `super::`, one blank
  line between groups, roughly longest line first within a group. Two blank lines after
  the `use` block of a file; one inside an inline `mod tests {}`.
- **Blank lines inside blocks**: an `impl` with several items has a blank line after its
  `{` and before its `}`; so does a function whose body has several paragraphs. A short
  function or a one-item trait impl has none.
- **Enums** list their variants one after the other: no blank line between them and no
  section comments. A variant is documented right above it.
- **Builders** are written one call per line. The closing parenthesis of a call wrapping a
  builder ends the builder's last line, never alone on its own line, and a blank line follows
  a multi-line builder statement:

  ```rust
  let params = ConnectParams::new("1")
      .size(1280, 720)
      .audio(&["audio/L16"])
      .keepalive(Duration::from_secs(5));

  ```

- **`let … else`**: either on one line, `let Some(x) = map.get(name) else { return };`,
  or with the `else` block on its own lines. Never a chained, multi-line expression
  inside the `let … else`: bind each step on its own line instead.
- **Destructuring**: a tuple or array pattern binding many names, or too long for its
  line, is written one name per line, the closing bracket sharing its line with the `=`.
  A short one stays on one line, `let (frame, cursor) = display.frame_and_cursor();`.
- **Or-patterns** in a `match` arm are written one alternative per line, each line
  ending with its `|`, the last one carrying the `=>`:

  ```rust
  AttrRole::State |
  AttrRole::Status => …,
  ```

  An or-pattern nested inside another pattern stays on one line:
  `Some(WsError::ConnectionClosed | WsError::AlreadyClosed) => …`.
- **Scrutinees**: no chained, multi-line or multi-step expression as the scrutinee of a
  `match` or a `let … else` (`match a().and_then(|()| b()) { … }`): bind or check each
  step first, then match on the last one alone.
- **Width**: doc comments and comments are wrapped at about 92 columns. Code lines are
  not hard-wrapped, but kept readable (most stay under ~100).
- **Closures**: a closure is for what captures its environment, or is given inline to an
  adapter (`map`, `filter`, …). A helper that captures nothing is a nested `fn`, documented
  like any other item, rather than a closure bound with `let`.
- **Names inside an import's braces** are kept sorted when one is added, rather than
  appended at the end.
- **No `match` on a `bool`**: `match flag { true => …, false => … }` is an `if`, an early
  `return` when one side ends the function.
- **Struct fields** are ordered by meaning: the fields about the same thing are grouped,
  and a field the others depend on or describe comes before them, the "parent" first
  (the socket before its address, the session before the state of what it took).
- **No tuple structs** wrapping a single value: the field is named, or, when the wrapper
  adds nothing, a type alias is used instead.
- **No type aliases to shorten a compound type**: write the type out where it is used, or
  give it a struct with named fields when it deserves a name. An alias is only for the plain
  rename of a wrapper, as `Result<T>` is.
- Long definitions are split by section markers: `// --- Buffers --- //`.
- Comments and doc comments describe the code as it is now: they do not mention what it
  replaced or how it compares to an older version.

## Naming

- Abbreviations in use: `config`, `ctx`, `err`, `res`, `buf`. Spelled out: `command`
  (never `cmd`), `instruction`, `connection`.
- Operations that read or write what a server or a file holds are `get_` / `set_` / `list_`
  / `delete_`; predicates are `is_` / `has_`; what builds a value from another is `from_` or
  `with_`.
- Tests have no `test_` prefix: `login_and_list_connections`, `composite_masks`.

## Visibility

- Inside a module that is already private, items are plain `pub`. Use `pub(super)` or
  `pub(crate)` only where it actually narrows visibility, as on a method of a type the
  crate makes public.
- The root of the library re-exports nothing: it declares the modules, and a type is
  reached through the module it belongs to (`guactun::client::Session`).

## Design

- The layers depend downwards only: `protocol` knows nothing of the network, `display` and
  `client` use it, `terminal` uses both. A new feature goes in the layer its dependencies
  say.
- An instruction is one enum, `protocol::Instruction`, whose variants have typed fields, with
  `Other(&str)` for what is not known. Nothing but its parsing reads the text of an
  instruction, and what acts on instructions is given variants, never strings.
- Memory matters: what is read is borrowed from the buffer it was read into, what is written
  goes straight into the buffer that is sent, and the buffers are reused rather than allocated
  for each message. A change adding an allocation on the path of every instruction has to say
  why.
- A token is a secret: it is never printed, `Debug` shows names and not values, and a file
  holding one is readable by its owner alone.

## Documentation and messages

- Every item is documented in full prose sentences, saying what it is and why, linking
  to related items with [`…`]. Comments explain why, not what. Open work is marked
  `TODO: …`.
- Errors: a capitalized sentence with no final period, names quoted with `{:?}`:
  `"Invalid server URL {0:?}"`.
- What a program prints is a capitalized sentence with no final period.

## Tests

- Integration tests go in `guactun/tests/`, against the in-process server of
  `tests/tunnel.rs` when they need one. The viewer is tested as a program, in
  `guacview/tests/`.
- A multi-step test body is split into paragraphs by blank lines, with a blank line after
  the opening brace and before the closing one.
- A test that opens a window is `#[ignore]`d, and run by hand.
