; Prisma highlights, after tree-sitter-prisma's upstream query but reworked
; for GPUI Component's highlighter: a capture hides the ones inside it, so
; nothing wraps a node whose parts have colours of their own (as `arguments`
; would), and which of two patterns on one node wins isn't settled by their
; order, so no node is matched twice. Anything uncaptured keeps the editor's
; own colour.

(developer_comment) @comment
(comment) @comment.doc

["datasource" "enum" "generator" "model" "view" "type"] @keyword

; `model User {`, `enum Role {`, `datasource db {`: the name being declared.
(model_declaration (identifier) @type)
(view_declaration (identifier) @type)
(enum_declaration (identifier) @type)
(type_declaration (identifier) @type)
(generator_declaration (identifier) @variable.special)
(datasource_declaration (identifier) @variable.special)

; `id Int @id`: the field, then its type.
(column_declaration (identifier) @property)
(column_type (identifier) @type)
(column_type (maybe) @operator)

; `@id`, `@default(…)`, `@db.VarChar(…)`, `@@map(…)`.
["@" "@@"] @attribute
(attribute (identifier) @attribute)
(attribute (call_expression (identifier) @attribute))
(attribute (call_expression (member_expression) @attribute))
(block_attribute_declaration (identifier) @attribute)
(block_attribute_declaration (call_expression (identifier) @attribute))

; `provider = "…"` and `name: "…"`.
(assignment_expression (variable) @property)
(type_expression (identifier) @property)

; Calls outside attributes: `env("…")`, `@default(autoincrement())`'s inner call.
(assignment_expression (call_expression (identifier) @function))
(arguments (call_expression (identifier) @function))
(enumeral) @constant
(arguments (identifier) @constant)

(string) @string
(number) @number
[(true) (false)] @boolean
(null) @constant

["(" ")" "[" "]" "{" "}"] @punctuation.bracket
["," "." ":"] @punctuation.delimiter
"=" @operator
