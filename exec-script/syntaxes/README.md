# Syntax Highlighting for `.vrun` Scripts

This directory contains editor syntax definitions for portable `neotales-exec-script` files
(default extension `.vrun`).

## Included Definitions

| Editor / Tool | Files |
| --- | --- |
| TextMate (VS Code, Sublime Text, JetBrains IDEs, Shiki) | [vrun.tmLanguage.json](vrun.tmLanguage.json) |
| VS Code local extension | [vscode/package.json](vscode/package.json), [vscode/language-configuration.json](vscode/language-configuration.json) |
| Vim / Neovim | [vim/ftdetect/vrun.vim](vim/ftdetect/vrun.vim), [vim/syntax/vrun.vim](vim/syntax/vrun.vim) |

## Installation

### VS Code

Copy `syntaxes/` into a local extension folder under `~/.vscode/extensions/neotales-vrun/`
(preserving the relative path between `vscode/package.json` and `../vrun.tmLanguage.json`, or
referencing the `syntaxes/vscode/` directory directly during development).

To associate a custom file extension (for example `.myrun`) with `.vrun` highlighting in VS Code
`settings.json`:

```json
{
  "files.associations": {
    "*.myrun": "vrun"
  }
}
```

### Vim / Neovim

Add the `syntaxes/vim/` directory to your `runtimepath`, or copy `ftdetect/vrun.vim` and
`syntax/vrun.vim` into `~/.vim/` (or `~/.config/nvim/`). To associate a custom extension, add an
`autocmd` to your configuration:

```vim
autocmd BufRead,BufNewFile *.myrun setfiletype vrun
```

### Sublime Text / JetBrains IDEs

Import `vrun.tmLanguage.json` via your editor's TextMate bundle settings and map `.vrun` (or your
chosen extension) to the `Vrun` scope (`source.vrun`).
