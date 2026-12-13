" Vim syntax file for portable .vrun command scripts

if exists("b:current_syntax")
  finish
endif

syn match vrunComment "\(^\|\s\)\zs#.*$" contains=@Spell
syn match vrunLineCont "\\$"
syn keyword vrunBuiltin export dotenv unset cd pwd cwd pushd popd exit set shift mkdir sleep rm cp mv touch
syn keyword vrunFallback echo cat print printf which
syn keyword vrunConditional if elseif elif else for while try catch switch case default
syn keyword vrunControl continue fallthrough break return
syn keyword vrunBoolean true false

syn match vrunTest "\(^\|[\s(&|!]\)\@<=-[efdznsLx]\(\s\)\@="
syn match vrunOperator "&&\|||\||\|==\|!=\|<=\|>=\|>>\|>\|2>>\|2>\|<\|;\|(\|)\|\(^\|[\s(]\)\@<=!\(\s\)\@=\|\s\@<=[{}]\(\s\|;\||\|&\|>\|<\|)\|$\)\@="
syn match vrunAssignment "\<[A-Za-z_][A-Za-z0-9_]*="
syn match vrunVariable "\$\(EXIT_CODE\|PWD\|OLDPWD\)\>"
syn match vrunVariable "\$\([0-9]\+\|[@#]\)"
syn match vrunVariable "\$VAEL_[A-Za-z0-9_]\+"
syn match vrunVariable "\$[A-Za-z_][A-Za-z0-9_]*"
syn match vrunVariable "\${[^}]\+}"
syn match vrunEscape contained "\\[\"\\$ntr]"

syn region vrunSingleString start="'" end="'"
syn region vrunDoubleString start='"' end='"' contains=vrunVariable,vrunEscape,vrunLineCont,vrunCommandSubst,vrunArithmetic
syn region vrunCommandSubst start="\$(\%((\)\@!" end=")" contains=ALLBUT,vrunSingleString
syn region vrunArithmetic start="\$((" end="))" contains=vrunVariable
syn match vrunRedirect "2>&1\|1>&2\|&>>\|&>\|<<<"
" The transparent region owns the delimiter; a contained region colours only the body.
syn cluster vrunHereDocHeader contains=vrunComment,vrunLineCont,vrunBuiltin,vrunFallback,vrunConditional,vrunControl,vrunBoolean,vrunTest,vrunOperator,vrunAssignment,vrunVariable,vrunSingleString,vrunDoubleString,vrunCommandSubst,vrunArithmetic,vrunRedirect
syn region vrunHereDocOuter transparent keepend matchgroup=vrunRedirect start="\%(<\)\@<!<<[ \t]*\z([A-Za-z_][A-Za-z0-9_]*\)\>" end="^\z1$" contains=@vrunHereDocHeader,vrunHereDoc
syn region vrunHereDocOuter transparent keepend matchgroup=vrunRedirect start="\%(<\)\@<!<<[ \t]*'\z([^']\+\)'" end="^\z1$" contains=@vrunHereDocHeader,vrunHereDocLiteral
syn region vrunHereDocOuter transparent keepend matchgroup=vrunRedirect start='\%(<\)\@<!<<[ \t]*"\z([^"]\+\)"' end="^\z1$" contains=@vrunHereDocHeader,vrunHereDocLiteral
syn region vrunHereDoc contained start="^" end="\%$" contains=vrunVariable,vrunCommandSubst,vrunArithmetic
syn region vrunHereDocLiteral contained start="^" end="\%$"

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
hi def link vrunControl Statement
hi def link vrunArithmetic Special
hi def link vrunRedirect Operator
hi def link vrunHereDoc String
hi def link vrunHereDocLiteral String

let b:current_syntax = "vrun"
