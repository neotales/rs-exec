# Syntax highlighting for `.vrun` scripts

This directory contains editor syntax definitions for portable `neotales-exec-script` files
(default extension `.vrun`).

## Included definitions

| Editor / Tool | Files |
| --- | --- |
| TextMate (VS Code, Sublime Text, JetBrains IDEs, Shiki) | [vrun.tmLanguage.json](vscode/syntaxes/vrun.tmLanguage.json) |
| VS Code local extension | [vscode/package.json](vscode/package.json), [vscode/language-configuration.json](vscode/language-configuration.json) |
| Vim / Neovim | [vim/ftdetect/vrun.vim](vim/ftdetect/vrun.vim), [vim/syntax/vrun.vim](vim/syntax/vrun.vim) |

Heredoc highlighting recognizes common unquoted, single-quoted, and double-quoted delimiters
without treating the rest of the command header as body text. The editor definitions do not
queue multiple heredocs on one command line.

## Installation

### VS Code

Copy `syntaxes/vscode/` to `~/.vscode/extensions/neotales-vrun/` so `package.json` is directly
inside the destination folder. Reload VS Code and open a `.vrun` file. The copied folder includes
the language configuration and grammar, so it does not need the rest of the checkout.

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
