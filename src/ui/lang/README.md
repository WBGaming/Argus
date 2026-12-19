# Argus UI translations

English and German are written directly in the code (`t("English", "Deutsch")`,
`l10n!("{n} stars", "{n} Sterne", n = n)`). Every other language is a TOML file that maps
the English text to its translation.

## Adding a language

1. Regenerate the template so it contains every current text:

   ```
   cargo test --lib write_translation_template -- --ignored
   ```

2. Copy `template.toml` to `<code>.toml` (for example `fr.toml`) and fill in the header:

   ```toml
   [language]
   code = "fr"
   name = "Français"          # shown in the language picker, in the language itself
   thousands_separator = " "  # optional, default ","
   decimal_separator = ","    # optional, default "."
   ```

3. Translate the values under `[strings]`. Empty values fall back to English, so a
   partial translation is fine.

4. Try it without rebuilding: put the file into a `lang/` folder next to `config.toml`
   (the Argus data folder) and restart Argus. Files there override built-in ones with the
   same `code`.

5. To ship it, place the file here and add it to `BUILTIN_CATALOGS` in `src/ui/i18n.rs`:

   ```rust
   const BUILTIN_CATALOGS: &[&str] = &[include_str!("lang/fr.toml")];
   ```

   `cargo test --lib` then checks that every file here is built in and keeps the
   placeholders of the English original.

## Rules

- Keep placeholders exactly: `{}`, `{0}`, `{n}`, `{:.1}`, `{name:+.2}`. Named ones (`{n}`)
  may move freely. Plain `{}` are filled in order; to reorder them, number them from 0
  (`"{} of {}"` can become `"{1} : {0}"`, keeping any format such as `{1:.1}`).
- `{{` and `}}` are literal braces.
- Keys of the form `"context|English"` exist only where the same English text needs two
  different translations (`tc()` in the code). Otherwise translate the plain key.
- When the English text in the code changes, the old key no longer matches and that line
  shows English again until the file is updated from a fresh template.
