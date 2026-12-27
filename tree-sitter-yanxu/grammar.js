module.exports = grammar({
  name: 'yanxu',

  extras: $ => [/\s/, $.comment],
  word: $ => $.identifier,
  conflicts: $ => [
    [$.match_statement, $.match_expression],
  ],

  rules: {
    source_file: $ => repeat(choice($._statement, $.public_import_statement, $.public_member_import_statement)),

    comment: _ => token(choice(seq('#', /.*/), seq('//', /.*/))),

    _statement: $ => choice(
      $.declaration, $.function_declaration, $.class_declaration, $.enum_declaration,
      $.protocol_declaration, $.assignment, $.compound_assignment, $.print_statement,
      $.return_statement, $.import_statement, $.member_import_statement, $.if_statement,
      $.match_statement, $.while_statement, $.for_statement, $.break_statement,
      $.continue_statement, $.try_statement, $.throw_statement, $.expression_statement
    ),

    declaration: $ => seq(
      optional('公'),
      choice('令', '定'),
      choice(
        seq($.identifier, optional($.type_annotation)),
        $.tuple_pattern,
        $.list_pattern
      ),
      '为',
      $.expression,
      choice('；', ';')
    ),
    _pattern: $ => choice(
      $.tuple_pattern,
      $.list_pattern,
      seq($.identifier, optional($.type_annotation))
    ),
    tuple_pattern: $ => seq(
      choice('（', '('),
      $._pattern,
      choice(',', '，'),
      optional(seq(
        $._pattern,
        repeat(seq(choice(',', '，'), $._pattern)),
        optional(choice(',', '，'))
      )),
      choice('）', ')')
    ),
    rest_pattern: $ => seq('...', $.identifier, optional($.type_annotation)),
    list_pattern: $ => seq(
      choice('【', '['),
      optional(seq(
        choice($.rest_pattern, $._pattern),
        repeat(seq(choice(',', '，'), choice($.rest_pattern, $._pattern))),
        optional(choice(',', '，'))
      )),
      choice('】', ']')
    ),
    assignment: $ => seq('置', $.expression, '为', $.expression, choice('；', ';')),
    compound_assignment: $ => seq(
      $.expression,
      choice('+=', '-=', '*=', '/=', '%=', '&=', '|=', '^=', '<<=', '>>=', '>>>='),
      $.expression,
      choice('；', ';')
    ),
    print_statement: $ => seq('言', $.expression, choice('；', ';')),
    return_statement: $ => seq('归', optional($.expression), choice('；', ';')),
    break_statement: _ => seq('跳出', choice('；', ';')),
    continue_statement: _ => seq('继续', choice('；', ';')),
    import_statement: $ => seq('引', $.string, choice('为', '作'), $.identifier, choice('；', ';')),
    public_import_statement: $ => seq('公', '引', $.string, choice('为', '作'), $.identifier, choice('；', ';')),
    import_member: $ => seq(
      field('name', $.identifier),
      optional(seq(choice('为', '作'), field('alias', $.identifier)))
    ),
    member_import_statement: $ => seq('引', $.string, '取', commaSep1($.import_member), choice('；', ';')),
    public_member_import_statement: $ => seq('公', '引', $.string, '取', commaSep1($.import_member), choice('；', ';')),
    type_param: $ => seq(
      field('name', $.identifier),
      optional(seq(choice('：', ':'), $.type_path, repeat(seq('+', $.type_path))))
    ),
    type_params: $ => seq('<', commaSep1($.type_param), '>'),
    type_args: $ => seq('<', commaSep1($.type), '>'),
    function_declaration: $ => seq(optional('公'), optional('异'), '法', field('name', $.identifier),
      optional($.type_params), choice('（', '('),
      optional(commaSep1($.parameter)), choice('）', ')'), optional($.type_annotation), '则',
      repeat($._statement), '终'),
    parameter: $ => seq(
      optional('...'),
      $.identifier,
      optional($.type_annotation),
      optional(seq('为', $.expression))
    ),
    class_declaration: $ => seq(optional('公'), '类', field('name', $.identifier),
      optional($.type_params),
      optional(seq('承', field('superclass', $.type_path), optional($.type_args))),
      optional(seq('纳', commaSep1(seq(field('protocol', $.type_path), optional($.type_args))))),
      '则', repeat($.class_member), '终'),
    class_member: $ => choice($.field_declaration, $.method_declaration),
    enum_declaration: $ => seq(
      optional('公'),
      '枚',
      field('name', $.identifier),
      optional($.type_params),
      '则',
      repeat($.enum_member),
      '终'
    ),
    enum_member: $ => choice($.enum_variant, $.method_declaration),
    enum_variant: $ => seq(
      field('name', $.identifier),
      optional(seq(
        choice('（', '('),
        optional(seq(commaSep1($.enum_variant_field), optional(choice(',', '，')))),
        choice('）', ')')
      )),
      optional(choice('；', ';', ',', '，'))
    ),
    enum_variant_field: $ => choice(
      seq(field('name', $.identifier), choice('：', ':'), $.type),
      $.type
    ),
    member_modifiers: _ => repeat1(choice('公', '私', '只', '静')),
    field_declaration: $ => seq(optional($.member_modifiers), '域', field('name', $.identifier),
      $.type_annotation, optional(seq('为', $.expression)), choice('；', ';')),
    method_declaration: $ => seq(optional($.member_modifiers), optional('异'), '法', field('name', $.identifier),
      optional($.type_params), choice('（', '('),
      optional(commaSep1($.parameter)), choice('）', ')'), optional($.type_annotation), '则',
      repeat($._statement), '终'),
    protocol_declaration: $ => seq(optional('公'), '协', field('name', $.identifier),
      optional($.type_params), '则',
      repeat(choice($.protocol_field, $.protocol_method)), '终'),
    protocol_field: $ => seq('域', field('name', $.identifier), $.type_annotation, choice('；', ';')),
    protocol_method: $ => seq(optional('异'), '法', field('name', $.identifier),
      optional($.type_params), choice('（', '('),
      optional(commaSep1($.parameter)), choice('）', ')'), optional($.type_annotation), choice('；', ';')),
    expression_statement: $ => seq($.expression, choice('；', ';')),

    else_if_clause: $ => seq(choice('否则若', '或若'), $.expression, '则', repeat($._statement)),
    if_statement: $ => seq(
      '若', $.expression, '则', repeat($._statement),
      repeat($.else_if_clause),
      optional(seq('否则', repeat($._statement))),
      '终'
    ),
    match_statement: $ => seq(
      '匹',
      $.expression,
      '则',
      repeat1($.match_arm),
      '终'
    ),
    match_expression: $ => seq(
      '匹',
      $.expression,
      '则',
      repeat1($.match_arm),
      '终'
    ),
    match_arm: $ => seq(
      '案',
      $.match_pattern,
      optional(seq('若', $.expression)),
      choice(
        seq('=>', choice(
          $._statement,
          seq($.expression, optional(choice(',', '，')))
        )),
        seq('则', repeat($._statement), '终', optional(choice('；', ';', ',', '，')))
      )
    ),
    match_pattern: $ => prec.left(1, seq(
      $._match_pattern_atom,
      repeat(seq('|', $._match_pattern_atom))
    )),
    _match_pattern_atom: $ => choice(
      $.match_variant_pattern,
      $.match_tuple_pattern,
      $.match_list_pattern,
      $.match_typed_pattern,
      $.match_literal_pattern,
      $.identifier
    ),
    match_literal_pattern: $ => choice(
      seq('-', $.number),
      $.number,
      $.string,
      '真',
      '假',
      '空'
    ),
    match_typed_pattern: $ => prec(2, seq($.identifier, $.type_annotation)),
    match_variant_pattern: $ => prec(3, choice(
      seq(
        $.identifier,
        repeat1(seq('.', $.identifier)),
        optional(seq(choice('（', '('), optional(commaSep1($.match_pattern)), choice('）', ')')))
      ),
      seq(
        '.',
        field('variant', $.identifier),
        optional(seq(choice('（', '('), optional(commaSep1($.match_pattern)), choice('）', ')')))
      ),
      seq(
        field('variant', $.identifier),
        choice('（', '('),
        optional(commaSep1($.match_pattern)),
        choice('）', ')')
      )
    )),
    match_tuple_pattern: $ => seq(
      choice('（', '('),
      optional(seq(
        $.match_pattern,
        repeat(seq(choice(',', '，'), $.match_pattern)),
        optional(choice(',', '，'))
      )),
      choice('）', ')')
    ),
    match_rest_pattern: $ => seq('...', $.identifier, optional($.type_annotation)),
    match_list_pattern: $ => seq(
      choice('【', '['),
      optional(seq(
        choice($.match_rest_pattern, $.match_pattern),
        repeat(seq(choice(',', '，'), choice($.match_rest_pattern, $.match_pattern))),
        optional(choice(',', '，'))
      )),
      choice('】', ']')
    ),
    while_statement: $ => seq('当', $.expression, '则', repeat($._statement), '终'),
    for_statement: $ => seq('逐', $.identifier, optional($.type_annotation), '于',
      $.expression, '则', repeat($._statement), '终'),
    finally_clause: $ => seq('终了', '则', repeat($._statement)),
    try_statement: $ => seq(
      '试', '则', repeat($._statement),
      choice(
        seq('救', $.identifier, '则', repeat($._statement), optional($.finally_clause)),
        $.finally_clause
      ),
      '终'
    ),
    throw_statement: $ => seq('抛', $.expression, choice('；', ';')),

    type_annotation: $ => seq(choice('：', ':'), $.type),
    type: $ => choice($.union_type, $._type_primary),
    union_type: $ => prec.left(1, seq($._type_primary, repeat1(seq('|', $._type_primary)))),
    _type_primary: $ => choice($.nullable_type, $.generic_type, $.function_type, $.named_type),
    nullable_type: $ => prec(3, seq(choice($.generic_type, $.function_type, $.named_type), choice('?', '？'))),
    generic_type: $ => prec(2, seq($.type_path, '<', commaSep1($.type), '>')),
    function_type: $ => prec(4, seq('法', choice('（', '('), optional(commaSep1($.type)), choice('）', ')'), choice('：', ':'), $.type)),
    named_type: $ => choice($.type_path, '法', '类', '协', '枚', '空'),
    type_path: $ => prec.right(10, seq($.identifier, repeat(seq('.', $.identifier)))),

    expression: $ => choice(
      $.identifier, $.number, $.string, $.interpolated_string, $.lambda_expression,
      $.match_expression, '真', '假', '空', '此', $.super_expression,
      $.list, $.tuple, $.map, $.unary_expression, $.await_expression, $.binary_expression,
      $.type_test_expression, $.call_expression, $.member_expression, $.index_expression
    ),
    interpolated_string: $ => choice(
      seq('插「', repeat(choice(/[^」{}\\]+/, /\\./, '{{', '}}', $.interpolation)), '」'),
      seq('插"', repeat(choice(/[^"{}\\]+/, /\\./, '{{', '}}', $.interpolation)), '"'),
      seq('插“', repeat(choice(/[^”{}\\]+/, /\\./, '{{', '}}', $.interpolation)), '”')
    ),
    interpolation: $ => seq('{', $.expression, '}'),
    lambda_expression: $ => prec.right(0, seq(
      optional('异'),
      '法',
      choice('（', '('),
      optional(commaSep1($.parameter)),
      choice('）', ')'),
      optional($.type_annotation),
      choice(
        seq('=>', $.expression),
        seq('则', repeat($._statement), '终')
      )
    )),
    super_expression: $ => prec(13, seq('父', '.', $.identifier)),
    type_test_expression: $ => prec.left(4, seq($.expression, '是', $.type)),
    list: $ => seq(choice('【', '['), optional(commaSep($.expression)), choice('】', ']')),
    tuple: $ => seq(choice('（', '('), commaSep1($.expression), choice('）', ')')),
    map: $ => seq('{', optional(commaSep(seq($.expression, choice('：', ':'), $.expression))), '}'),
    unary_expression: $ => prec(12, seq(choice('非', '!', '-', '~'), $.expression)),
    await_expression: $ => prec(12, seq('候', $.expression)),
    binary_expression: $ => choice(
      ...[
        ['或', 1], ['且', 2],
        ['等于', 3], ['==', 3], ['不等于', 3], ['!=', 3],
        ['大于', 5], ['>', 5], ['小于', 5], ['<', 5],
        ['不小于', 5], ['大于等于', 5], ['>=', 5], ['不大于', 5], ['小于等于', 5], ['<=', 5],
        ['|', 6], ['^', 7], ['&', 8],
        ['<<', 9], ['>>', 9], ['>>>', 9],
        ['加', 10], ['+', 10], ['减', 10], ['-', 10],
        ['乘', 11], ['*', 11], ['×', 11], ['除', 11], ['/', 11], ['÷', 11], ['整除', 11], ['%', 11]
      ].map(([op, level]) => prec.left(level, seq($.expression, op, $.expression)))
    ),
    type_apply_expression: $ => prec(13, seq(
      choice($.identifier, $.member_expression),
      $.type_args
    )),
    call_expression: $ => prec(13, seq(
      choice($.expression, $.type_apply_expression),
      choice('（', '('),
      optional(commaSep($.expression)),
      choice('）', ')')
    )),
    member_expression: $ => prec(13, seq(
      choice($.expression, $.type_apply_expression),
      '.',
      $.identifier
    )),
    index_expression: $ => prec(13, seq($.expression, choice('【', '['), optional($.expression),
      optional(seq(choice('：', ':'), optional($.expression))), choice('】', ']'))),

    identifier: _ => /[^0-9\s\(\)（）\[\]【】{},，:：.;；+\-*×\/÷%&^~!=><|?#？「」“”][^\s\(\)（）\[\]【】{},，:：.;；+\-*×\/÷%&^~!=><|?#？「」“”]*/,
    number: _ => token(choice(
      /0[xX][0-9a-fA-F](_?[0-9a-fA-F])*/,
      /0[bB][01](_?[01])*/,
      /0[oO][0-7](_?[0-7])*/,
      /\d(_?\d)*(\.\d(_?\d)*)?([eE][+-]?\d(_?\d)*)?/
    )),
    string: _ => token(choice(
      seq('「', repeat(choice(/[^」\\]/, /\\./)), '」'),
      seq('"', repeat(choice(/[^"\\]/, /\\./)), '"'),
      seq('“', repeat(choice(/[^”\\]/, /\\./)), '”')
    ))
  }
});

function commaSep(rule) { return commaSep1(rule); }
function commaSep1(rule) { return seq(rule, repeat(seq(choice(',', '，'), rule))); }
