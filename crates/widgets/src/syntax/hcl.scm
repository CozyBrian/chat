; HCL / Terraform highlights, after tree-sitter-hcl's upstream query, using
; the capture names GPUI Component's themes colour. Which of two patterns on
; one node wins isn't settled by their order, so no node is matched twice;
; anything uncaptured keeps the editor's own colour.

(comment) @comment

; `resource "aws_instance" "web" {`: the block type, then its labels.
(block (identifier) @type)
(block (string_lit) @string.special)

; `name = value` and `{ key = value }`.
(attribute (identifier) @property)
((object_elem key: (expression (variable_expr (identifier) @property)))
  (#not-any-of? @property "var" "local" "module" "data" "each" "count" "self" "path" "terraform"))

(function_call (identifier) @function)

; `var.x`, `local.y`, `each.key`: the root, then its attributes.
((variable_expr (identifier) @variable.special)
  (#any-of? @variable.special "var" "local" "module" "data" "each" "count" "self" "path" "terraform"))
(get_attr (identifier) @property)

; A capture hides the ones inside it, so templates are coloured piece by
; piece, leaving `${…}` to its own colours.
(string_lit) @string
(quoted_template_start) @string
(quoted_template_end) @string
(template_literal) @string
(heredoc_identifier) @punctuation.special
(heredoc_start) @punctuation.special
(numeric_lit) @number
(bool_lit) @boolean
(null_lit) @constant

[
  (template_interpolation_start)
  (template_interpolation_end)
  (template_directive_start)
  (template_directive_end)
  (strip_marker)
] @punctuation.special

[
  "for" "in" "if" "else" "endif" "endfor"
] @keyword

[
  "!" "!=" "%" "&&" "*" "+" "-" "/" "<" "<=" "=" "==" "=>" ">" ">=" "?" "||" ":"
] @operator

["." ".*" "," "[*]"] @punctuation.delimiter

[
  "(" ")" "[" "]"
  (block_start) (block_end) (object_start) (object_end) (tuple_start) (tuple_end)
] @punctuation.bracket

(ellipsis) @punctuation.special
