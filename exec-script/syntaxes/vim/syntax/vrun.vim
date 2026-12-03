" Vim syntax file for portable .vrun command scripts

if exists("b:current_syntax")
  finish
endif

syn match vrunComment "#.*$" contains=@Spell
syn match vrunLineCont "\\$"
syn keyword vrunBuiltin export dotenv unset cd pwd cwd pushd popd exit
syn keyword vrunFallback echo cat print printf which
syn keyword vrunConditional if elseif elif else
syn keyword vrunBoolean true false

syn match vrunTest "\(^\|[\s(&|!]\)\@<=-[efdzn]\(\s\)\@="
syn match vrunOperator "&&\|||\||\|==\|!=\|<=\|>=\|>>\|>\|2>>\|2>\|<\|;\|(\|)\|\(^\|[\s(]\)\@<=!\(\s\)\@=\|\s\@<=[{}]\(\s\|;\||\|&\|>\|<\|)\|$\)\@="
syn match vrunAssignment "\<[A-Za-z_][A-Za-z0-9_]*="
syn match vrunVariable "\$\(EXIT_CODE\|PWD\|OLDPWD\)\>"
syn match vrunVariable "\$[0-9]\+\>"
syn match vrunVariable "\$[A-Za-z_][A-Za-z0-9_]*"
syn match vrunVariable "\${[^}]\+}"
syn match vrunEscape contained "\\[\"\\$ntr]"

syn region vrunSingleString start="'" end="'"
syn region vrunDoubleString start='"' end='"' contains=vrunVariable,vrunEscape,vrunLineCont,vrunGotmpl,vrunCommandSubst
syn region vrunCommandSubst start="\$(" end=")" contains=ALLBUT,vrunSingleString

syn keyword vrunGotmplKeyword contained if else end range with define template block nil true false
syn match vrunGotmplField contained "\.\(env\|os\|cwd\|args\|flags\|positional\)\(\.[A-Za-z_][A-Za-z0-9_]*\)*"
syn region vrunGotmpl start="{{" end="}}" contains=vrunGotmplKeyword,vrunGotmplField,vrunDoubleString

hi def link vrunComment Comment
hi def link vrunLineCont SpecialChar
hi def link vrunBuiltin Keyword
hi def link vrunFallback Function
hi def link vrunConditional Conditional
hi def link vrunBoolean Boolean
hi def link vrunTest Operator
hi def link vrunOperator Operator
hi def link vrunAssignment Identifier
hi def link vrunVariable Identifier
hi def link vrunEscape SpecialChar
hi def link vrunSingleString String
hi def link vrunDoubleString String
hi def link vrunCommandSubst Special
hi def link vrunGotmpl PreProc
hi def link vrunGotmplKeyword Conditional
hi def link vrunGotmplField Identifier

let b:current_syntax = "vrun"
