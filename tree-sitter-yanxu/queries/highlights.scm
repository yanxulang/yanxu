(comment) @comment
(string) @string
(interpolated_string) @string
(number) @number
(identifier) @variable

[
  "公" "令" "定" "置" "为" "言" "若" "则" "否则若" "或若" "否则" "匹" "案" "终"
  "当" "逐" "于" "跳出" "继续" "异" "候" "法" "类" "枚" "承" "父" "协" "纳" "域" "私" "只" "静"
  "引" "作" "归" "试" "救" "终了" "抛"
] @keyword

(member_import_statement
  "取" @keyword)

(public_member_import_statement
  "取" @keyword)

[
  "真" "假" "空"
] @constant.builtin

[
  "加" "+" "减" "-" "乘" "*" "×" "除" "/" "÷" "整除" "%"
  "&" "|" "^" "~" "<<" ">>" ">>>"
  "+=" "-=" "*=" "/=" "%=" "&=" "|=" "^=" "<<=" ">>=" ">>>="
  "且" "或" "非" "!" "等于" "==" "不等于" "!="
  "大于" ">" "小于" "<" "不小于" "大于等于" ">=" "不大于" "小于等于" "<="
  "是" "=>" "..."
] @operator

(function_declaration
  name: (identifier) @function)

(class_declaration
  (identifier) @type)

(enum_declaration
  name: (identifier) @type)

(enum_variant
  name: (identifier) @constant)

(protocol_declaration
  (identifier) @type)

(type_param
  name: (identifier) @type)

(named_type) @type
