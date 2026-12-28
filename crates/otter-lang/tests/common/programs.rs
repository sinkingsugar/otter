//! Generated programs of functions that call themselves and each other
//! (`flat.rs`): numbers of both kinds, texts, sequences, records and open
//! tables, as arguments, results and locals; branches, loops, failures in
//! the middle, a mesh variable read and written on the way.

pub struct Rng(u64);

impl Rng {
  pub fn new(seed: u64) -> Rng {
    let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    for _ in 0..4 {
      rng.next();
    }
    rng
  }
  fn next(&mut self) -> u64 {
    self.0 ^= self.0 << 13;
    self.0 ^= self.0 >> 7;
    self.0 ^= self.0 << 17;
    self.0
  }
  pub fn below(&mut self, n: usize) -> usize {
    (self.next() >> 20) as usize % n
  }
  fn chance(&mut self, percent: usize) -> bool {
    self.below(100) < percent
  }
  fn pick<T: Clone>(&mut self, from: &[T]) -> T {
    from[self.below(from.len())].clone()
  }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ty {
  Int,
  Float,
  Text,
  Ints,
  Record,
  Table,
}

const TYPES: [Ty; 6] = [
  Ty::Int,
  Ty::Float,
  Ty::Text,
  Ty::Ints,
  Ty::Record,
  Ty::Table,
];

impl Ty {
  fn source(self) -> &'static str {
    match self {
      Ty::Int => "Int",
      Ty::Float => "Float",
      Ty::Text => "String",
      Ty::Ints => "[Int]",
      Ty::Record => "{a: Int b: Float c: String}",
      Ty::Table => "Table",
    }
  }

  /// A literal of the type.
  fn literal(self) -> &'static str {
    match self {
      Ty::Int => "3",
      Ty::Float => "1.5",
      Ty::Text => "\"ab\"",
      Ty::Ints => "[1 2 3]",
      Ty::Record => "{a: 1 b: 0.5 c: \"r\"}",
      Ty::Table => "@none",
    }
  }
}

/// A function's input, output, and the parameters it has besides its depth.
#[derive(Clone)]
struct Signature {
  input: Ty,
  output: Ty,
  params: Vec<Ty>,
}

/// The names in scope, by type; the mutable ones among them.
#[derive(Clone, Default)]
struct Scope {
  names: Vec<(Ty, String)>,
  mutable: Vec<(Ty, String)>,
}

impl Scope {
  fn of(&self, ty: Ty) -> Vec<String> {
    let named = self.names.iter().filter(|(t, _)| *t == ty);
    named.map(|(_, n)| n.clone()).collect()
  }
  fn mutable(&self, ty: Ty) -> Vec<String> {
    let named = self.mutable.iter().filter(|(t, _)| *t == ty);
    named.map(|(_, n)| n.clone()).collect()
  }
}

/// Writes one function's body.
struct Body<'a> {
  rng: &'a mut Rng,
  functions: &'a [Signature],
  names: usize,
  calls: usize,
  /// What keeps a group off the flat stack.
  framed: bool,
  /// Without `Update` of a key, which came with this test.
  old: bool,
  out: String,
}

impl Body<'_> {
  fn name(&mut self) -> String {
    self.names += 1;
    format!("v{}", self.names)
  }

  fn line(&mut self, text: &str) {
    self.out += "  ";
    self.out += text;
    self.out += "\n";
  }

  /// Something of the type to read: a name, or a literal.
  fn value(&mut self, scope: &Scope, ty: Ty) -> String {
    let names = scope.of(ty);
    if names.is_empty() || ty != Ty::Table && self.rng.chance(10) {
      return ty.literal().to_string();
    }
    self.rng.pick(&names)
  }

  fn bind(&mut self, scope: &mut Scope, ty: Ty, value: &str) {
    let n = self.name();
    if self.rng.chance(35) {
      self.line(&format!("{value} | Var({n})"));
      scope.mutable.push((ty, n.clone()));
    } else {
      self.line(&format!("{value} = {n}"));
    }
    scope.names.push((ty, n));
  }

  /// A call, and what it outputs.
  fn call(&mut self, scope: &Scope, output: Option<Ty>) -> Option<(String, Ty)> {
    if self.calls == 0 {
      return None;
    }
    let fits: Vec<usize> = (0..self.functions.len())
      .filter(|f| output.is_none_or(|ty| self.functions[*f].output == ty))
      .collect();
    if fits.is_empty() {
      return None;
    }
    self.calls -= 1;
    let f = self.rng.pick(&fits);
    let signature = self.functions[f].clone();
    let input = self.value(scope, signature.input);
    let mut text = format!("{input} | F{f}(d: e");
    for (i, ty) in signature.params.iter().enumerate() {
      text += &format!(" p{i}: {}", self.value(scope, *ty));
    }
    Some((text + ")", signature.output))
  }

  fn number(&mut self, scope: &Scope, ty: Ty) -> String {
    match ty {
      Ty::Int if self.rng.chance(50) => (self.rng.below(9) as i64 - 3).to_string(),
      Ty::Float if self.rng.chance(50) => {
        ["0.5", "-2.0", "1.0", "0.1", "1000000.0", "0.0"][self.rng.below(6)].into()
      }
      ty => self.value(scope, ty),
    }
  }

  fn condition(&mut self, scope: &Scope) -> String {
    let order = ["IsLess", "IsMore", "IsLessEqual", "IsMoreEqual"];
    let equal = ["Is", "IsNot"];
    let test = if self.rng.chance(70) {
      self.rng.pick(&order)
    } else {
      self.rng.pick(&equal)
    };
    match self.rng.below(7) {
      0 | 1 => {
        let (x, y) = (self.value(scope, Ty::Int), self.number(scope, Ty::Int));
        format!("{x} | {test}({y})")
      }
      2 => {
        let (x, y) = (self.value(scope, Ty::Int), self.number(scope, Ty::Int));
        format!("{x} | Math.Add({y}) | {test}(3)")
      }
      3 | 4 => {
        // Now and then of a Float with an Int, or of what is not a number.
        let other = if self.rng.chance(80) {
          Ty::Float
        } else {
          Ty::Int
        };
        let (x, y) = (self.value(scope, Ty::Float), self.number(scope, other));
        format!("{x} | {test}({y})")
      }
      5 => {
        let (x, y) = (self.value(scope, Ty::Text), self.value(scope, Ty::Text));
        format!("{x} | {}({y})", self.rng.pick(&equal))
      }
      _ => {
        let which = self.rng.pick(&["All", "Any"]);
        let (x, y) = (self.value(scope, Ty::Int), self.number(scope, Ty::Int));
        format!("{x} | {which}({{{test}({y})}} {{IsLess(5)}})")
      }
    }
  }

  fn statement(&mut self, scope: &mut Scope, nest: usize) {
    match self.rng.below(if nest > 0 { 32 } else { 24 }) {
      0 | 1 => {
        // Division by zero, and overflow through repeated products.
        let ops = [
          "Add", "Subtract", "Multiply", "Divide", "Max", "Min", "Mod", "Add", "Subtract",
        ];
        let (x, y) = (self.value(scope, Ty::Int), self.number(scope, Ty::Int));
        let (one, two) = (self.rng.pick(&ops), self.rng.pick(&ops));
        let z = self.number(scope, Ty::Int);
        let value = if self.rng.chance(50) {
          format!("{x} | Math.{one}({y})")
        } else {
          format!("{x} | Math.{one}({y}) | Math.{two}({z})")
        };
        self.bind(scope, Ty::Int, &value);
      }
      2 | 3 => {
        let ops = ["Add", "Subtract", "Multiply", "Divide", "Max", "Mod"];
        let (op, x) = (self.rng.pick(&ops), self.value(scope, Ty::Float));
        // A Float with an Int on either side is a Float.
        let value = match self.rng.below(6) {
          0 => format!("{x} | Math.{op}({})", self.number(scope, Ty::Int)),
          1 => format!("{} | Math.{op}({x})", self.value(scope, Ty::Int)),
          _ => format!("{x} | Math.{op}({})", self.number(scope, Ty::Float)),
        };
        self.bind(scope, Ty::Float, &value);
      }
      4 => {
        let (value, ty) = match self.rng.below(8) {
          // Something of any type where a number is expected.
          5 | 6 => {
            let (given, ty) = (self.rng.pick(&TYPES), self.rng.pick(&TYPES[..2]));
            let given = self.value(scope, given);
            let any = if self.rng.chance(50) {
              format!("{given} | ToAny")
            } else {
              let n = self.name();
              self.line(&format!("{given} | ToAny = {n}"));
              n
            };
            let expect = ["ExpectInt", "ExpectFloat"][ty as usize];
            let value = if self.rng.chance(80) {
              format!("{any} | {expect}(default: {})", ty.literal())
            } else {
              format!("{any} | {expect}")
            };
            (value, ty)
          }
          7 => {
            let ty = self.rng.pick(&[Ty::Int, Ty::Float, Ty::Text]);
            let (x, y) = (self.value(scope, ty), self.value(scope, ty));
            let (n, test) = (self.name(), self.rng.pick(&["Is", "IsNot"]));
            self.line(&format!("{x} | {test}({y}) = {n}"));
            (format!("0 | If({{{n}}} {{1}} {{2}})"), Ty::Int)
          }
          0 => (
            format!("{} | ToFloat", self.value(scope, Ty::Int)),
            Ty::Float,
          ),
          1 => (format!("{} | ToInt", self.value(scope, Ty::Float)), Ty::Int),
          2 => (
            format!("{} | ToString", self.value(scope, Ty::Int)),
            Ty::Text,
          ),
          3 => (
            format!("{} | ToString", self.value(scope, Ty::Float)),
            Ty::Text,
          ),
          // Rarely a number: most texts here are not.
          _ => (
            format!("{} | ToString | ToInt", self.value(scope, Ty::Int)),
            Ty::Int,
          ),
        };
        self.bind(scope, ty, &value);
      }
      5..=8 => {
        if let Some((call, ty)) = self.call(scope, None) {
          self.bind(scope, ty, &call);
        }
      }
      9 => {
        // A shared sequence, changed: never seen through its other names.
        let n = self.name();
        let (s, x) = (self.value(scope, Ty::Ints), self.value(scope, Ty::Int));
        self.line(&format!("{s} | Var({n})"));
        self.line(&format!("{x} | Push({n})"));
        scope.names.push((Ty::Ints, n.clone()));
        scope.mutable.push((Ty::Ints, n));
      }
      10 => {
        let growing = scope.mutable(Ty::Ints);
        if !growing.is_empty() {
          let (x, s) = (self.value(scope, Ty::Int), self.rng.pick(&growing));
          self.line(&format!("{x} | Push({s})"));
        }
      }
      11 => {
        // Out of bounds now and then.
        let s = self.value(scope, Ty::Ints);
        let index = if self.rng.chance(70) {
          "0".into()
        } else {
          self.number(scope, Ty::Int)
        };
        self.bind(scope, Ty::Int, &format!("{s} | Take({index})"));
      }
      12 => {
        let (x, f) = (self.value(scope, Ty::Int), self.value(scope, Ty::Float));
        let t = self.value(scope, Ty::Text);
        self.bind(scope, Ty::Record, &format!("{{a: {x} b: {f} c: {t}}}"));
      }
      13 | 14 => {
        // Some of a record's fields set, by building it again or by name.
        let records = scope.mutable(Ty::Record);
        if records.is_empty() {
          let r = self.value(scope, Ty::Record);
          let n = self.name();
          self.line(&format!("{r} | Var({n})"));
          scope.names.push((Ty::Record, n.clone()));
          scope.mutable.push((Ty::Record, n));
          return;
        }
        let r = self.rng.pick(&records);
        let which = self.rng.below(8);
        let mut fields = Vec::new();
        for (i, (key, ty)) in [("a", Ty::Int), ("b", Ty::Float), ("c", Ty::Text)]
          .into_iter()
          .enumerate()
        {
          let value = if which >> i & 1 != 0 {
            match ty {
              Ty::Int if self.rng.chance(40) => format!("({r}.a | Math.Add(1))"),
              Ty::Text if self.rng.chance(40) => format!("([{r}.c \"+\"] | String.Join)"),
              ty => self.value(scope, ty),
            }
          } else {
            format!("{r}.{key}")
          };
          fields.push((key, value));
        }
        if self.old || self.rng.chance(60) {
          let fields: Vec<String> = fields.iter().map(|(k, v)| format!("{k}: {v}")).collect();
          self.line(&format!("{{{}}} | Update({r})", fields.join(" ")));
        } else {
          let (key, value) = &fields[self.rng.below(3)];
          let value = value.trim_start_matches('(').trim_end_matches(')');
          let value = if value.contains('|') {
            // A computed one: named first.
            let n = self.name();
            let whole = &fields.iter().find(|(k, _)| k == key).expect("a field").1;
            self.line(&format!("{} = {n}", &whole[1..whole.len() - 1]));
            n
          } else {
            value.to_string()
          };
          self.line(&format!("{value} | Update({r} \"{key}\")"));
        }
      }
      15 => {
        let r = self.value(scope, Ty::Record);
        if r.starts_with('{') {
          return;
        }
        let (field, ty) = self
          .rng
          .pick(&[(".a", Ty::Int), (".b", Ty::Float), (".c", Ty::Text)]);
        self.bind(scope, ty, &format!("{r}{field}"));
      }
      16 | 17 => {
        let (t, u) = (self.value(scope, Ty::Text), self.value(scope, Ty::Text));
        let (x, f) = (self.value(scope, Ty::Int), self.value(scope, Ty::Float));
        let value = match self.rng.below(7) {
          0 => format!("[{t} \"-\" {x} {f}] | String.Format"),
          1 => format!("[{t} {u}] | String.Join"),
          2 => format!("[{t} {u} {t}] | String.Join(\",\")"),
          3 => format!("{t} | String.ToUpper"),
          4 => format!("{t} | String.Replace(\"a\" \"bb\")"),
          5 => format!("{x} | ToString"),
          _ => format!("{t} | String.ToLower | String.Replace({u} \"\")"),
        };
        self.bind(scope, Ty::Text, &value);
      }
      18 => {
        let ty = self.rng.pick(&[Ty::Text, Ty::Ints]);
        let of = self.value(scope, ty);
        self.bind(scope, Ty::Int, &format!("{of} | Count"));
      }
      19 => {
        let texts = scope.mutable(Ty::Text);
        if !texts.is_empty() {
          let (t, to) = (self.value(scope, Ty::Text), self.rng.pick(&texts));
          self.line(&format!("{t} | AppendTo({to})"));
        }
      }
      20 => {
        let tables = scope.mutable(Ty::Table);
        if self.old {
          return;
        }
        if tables.is_empty() {
          let t = self.value(scope, Ty::Table);
          let n = self.name();
          self.line(&format!("{t} | Var({n})"));
          scope.names.push((Ty::Table, n.clone()));
          scope.mutable.push((Ty::Table, n));
          return;
        }
        let (t, x) = (self.rng.pick(&tables), self.value(scope, Ty::Int));
        if self.rng.chance(50) {
          let key = self.rng.pick(&["\"k\"", "\"a\"", "\"z\"", "\"ab\""]);
          self.line(&format!("{x} | Update({t} {key})"));
        } else {
          let key = scope.of(Ty::Text);
          if !key.is_empty() {
            let key = self.rng.pick(&key);
            self.line(&format!("{x} | Update({t} {key})"));
          }
        }
      }
      21 => {
        let t = self.value(scope, Ty::Table);
        let key = self.value(scope, Ty::Text);
        // Missing now and then: a failure.
        let value = if self.rng.chance(30) {
          format!("{t} | Take({key}) | ExpectInt")
        } else {
          format!("{t} | Take(\"k\") | If({{IsNone}} {{0}} {{ExpectInt}})")
        };
        self.bind(scope, Ty::Int, &value);
      }
      22 => self.line("m | Math.Add(1) | Update(m)"),
      23 => {
        let ty = self.rng.pick(&TYPES);
        let named = scope.mutable(ty);
        if named.is_empty() {
          let value = self.value(scope, ty);
          self.bind(scope, ty, &value);
          return;
        }
        let to = self.rng.pick(&named);
        let line = match self.call(scope, Some(ty)) {
          Some((call, _)) => format!("{call} | Update({to})"),
          None if ty == Ty::Int && self.rng.chance(50) => format!("Math.Inc({to})"),
          None => format!("{} | Update({to})", self.value(scope, ty)),
        };
        self.line(&line);
        if self.framed
          && let Some((call, ty)) = self.call(scope, Some(Ty::Int))
        {
          // The engine's: what this group calls, it calls on frames.
          let value = format!("Maybe({{{call}}} {{-7}} silent: true)");
          self.bind(scope, ty, &value);
        }
      }
      24 | 25 => {
        let (test, ty) = (self.condition(scope), self.rng.pick(&TYPES));
        let ty = if ty == Ty::Table { Ty::Int } else { ty };
        let n = self.name();
        self.line(&format!("If({{{test}}} {{"));
        self.branch(scope, nest, Some(ty));
        self.line("} {");
        self.branch(scope, nest, Some(ty));
        self.line(&format!("}}) = {n}"));
        scope.names.push((ty, n));
      }
      26 => {
        let test = self.condition(scope);
        self.line(&format!("When({{{test}}} {{"));
        self.branch(scope, nest, None);
        self.line("})");
      }
      27 => {
        let (x, n) = (self.value(scope, Ty::Int), self.number(scope, Ty::Int));
        let value = format!("{x} | Match([1 {{10}} 2 {{{n}}}] default: {{Math.Add(3)}})");
        self.bind(scope, Ty::Int, &value);
      }
      28 => {
        let times = self.rng.below(4);
        self.line("Repeat({");
        self.branch(scope, nest, None);
        self.line(&format!("}} times: {times})"));
      }
      29 | 30 => {
        // A loop on a condition; now and then one that starts with another.
        let (i, times) = (self.name(), self.rng.below(4));
        self.line(&format!("0 | Var({i})"));
        let inner = self.rng.chance(30).then(|| self.name());
        if let Some(j) = &inner {
          self.line(&format!("0 | Var({j})"));
        }
        self.line(&format!("While({{{i} | IsLess({times})}} {{"));
        if let Some(j) = &inner {
          self.line(&format!("While({{{j} | IsLess(2)}} {{ Math.Inc({j}) }})"));
        }
        self.line(&format!("Math.Inc({i})"));
        self.branch(scope, nest, None);
        self.line("})");
        scope.names.push((Ty::Int, i));
      }
      _ => {
        let (s, v) = (self.value(scope, Ty::Ints), self.name());
        self.line(&format!("{s} | ForEach({v} {{"));
        let mut inner = scope.clone();
        inner.names.push((Ty::Int, v));
        self.branch(&inner, nest, None);
        self.line("})");
      }
    }
  }

  /// A nested block, ending on a value of `output`.
  fn branch(&mut self, scope: &Scope, nest: usize, output: Option<Ty>) {
    let mut inner = scope.clone();
    for _ in 0..self.rng.below(3) {
      self.statement(&mut inner, nest - 1);
    }
    let line = match output {
      None => "none".into(),
      Some(ty) => match self.rng.chance(40).then(|| self.call(&inner, output)) {
        Some(Some((call, _))) => call,
        _ => self.value(&inner, ty),
      },
    };
    self.line(&line);
  }
}

/// The program of a seed. `old`: only what the language had at 06a1999.
pub fn generate(seed: u64, old: bool) -> String {
  let mut rng = Rng::new(seed);
  let count = 1 + rng.below(4);
  let framed = rng.chance(10);
  let kinds = if old { &TYPES[..5] } else { &TYPES[..] };
  let mut functions: Vec<Signature> = Vec::new();
  for f in 0..count {
    let output = [Ty::Int, Ty::Int, Ty::Float, Ty::Text, Ty::Record, Ty::Ints][rng.below(6)];
    let input = [Ty::Int, Ty::Int, Ty::Float, Ty::Text, Ty::Record][rng.below(5)];
    let params = (0..rng.below(5)).map(|_| rng.pick(kinds)).collect();
    functions.push(Signature {
      input: if f == 0 { Ty::Int } else { input },
      output: if f == 0 { Ty::Int } else { output },
      params,
    });
  }
  let mut text =
    String::from("@fn(Helper input: Int output: Int params: {} {\n  = h\n  h | Var(k)\n");
  for i in 0..30 {
    text += &format!("  k | Math.Add({i}) | Update(k)\n");
  }
  text += "  k | Math.Subtract(h)\n})\n";
  for (f, signature) in functions.iter().enumerate() {
    // Some bodies name their input, some use it as it is.
    let input = if rng.chance(70) { "x" } else { "input" };
    let mut scope = Scope::default();
    scope.names.push((signature.input, input.into()));
    scope.names.push((Ty::Int, "d".into()));
    for (i, ty) in signature.params.iter().enumerate() {
      scope.names.push((*ty, format!("p{i}")));
    }
    let (calls, statements) = (1 + rng.below(3), 2 + rng.below(8));
    let mut body = Body {
      rng: &mut rng,
      functions: &functions,
      names: 0,
      calls,
      framed,
      old,
      out: String::new(),
    };
    if input == "x" {
      body.line("= x");
    }
    if body.rng.chance(20) {
      body.line("d | Helper = h");
      scope.names.push((Ty::Int, "h".into()));
    }
    body.line("d | Math.Subtract(1) = e");
    body.line("d | If({IsLessEqual(0)} {");
    let base = body.value(&scope, signature.output);
    body.line(&base);
    body.line("} {");
    if !old {
      // The table type has no literal: every scope has one to start from.
      body.line("{} | Var(t0)");
      scope.names.push((Ty::Table, "t0".into()));
      scope.mutable.push((Ty::Table, "t0".into()));
    }
    for _ in 0..statements {
      body.statement(&mut scope, 2);
    }
    // A call in the last place too, whose output is the body's.
    let last = match body.call(&scope, Some(signature.output)) {
      Some((call, _)) => call,
      None => body.value(&scope, signature.output),
    };
    body.line(&last);
    body.line("})");
    let params: String = signature
      .params
      .iter()
      .enumerate()
      .map(|(i, ty)| format!(" p{i}: {}", ty.source()))
      .collect();
    text += &format!(
      "@fn(F{f} input: {} output: {} params: {{d: Int{params}}} uses: [m] mutates: [m] {{\n{}}})\n",
      signature.input.source(),
      signature.output.source(),
      body.out
    );
  }
  let d = 1 + rng.below(4);
  let mut arguments = String::new();
  for (i, ty) in functions[0].params.iter().enumerate() {
    arguments += &match ty {
      Ty::Table => format!(" p{i}: t0"),
      ty => format!(" p{i}: {}", ty.literal()),
    };
  }
  let table = if old {
    ""
  } else {
    "  {} | Var(t0) 5 | Update(t0 \"k\")\n"
  };
  text += &format!(
    "@fn(Main input: None output: Int params: {{}} uses: [m] mutates: [m] {{\n{table}  Maybe({{3 | F0(d: {d}{arguments})}} {{-9}} silent: true) = first\n  2 | F0(d: {d}{arguments}) | Math.Add(m) | Math.Add(first)\n}})\n"
  );
  text
}
