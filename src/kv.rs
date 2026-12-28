//! Valve's text KeyValues format ("VDF").

#[derive(Default)]
pub struct Kv {
    pub key: String,
    pub text: String,
    pub kids: Vec<Kv>,
}

static NONE: Kv = Kv { key: String::new(), text: String::new(), kids: Vec::new() };

impl Kv {
    /// Parses a document into a nameless root node. Damaged input gives a partial tree.
    pub fn parse(src: &str) -> Kv {
        let mut stack = vec![Kv::default()];
        let mut key: Option<String> = None;
        let mut it = src.chars().peekable();
        while let Some(c) = it.next() {
            match c {
                '"' => {
                    let mut s = String::new();
                    while let Some(c) = it.next() {
                        match c {
                            '"' => break,
                            '\\' => match it.next() {
                                Some('n') => s.push('\n'),
                                Some('t') => s.push('\t'),
                                Some(c) => s.push(c),
                                None => {}
                            },
                            c => s.push(c),
                        }
                    }
                    match key.take() {
                        None => key = Some(s),
                        Some(key) => {
                            let kv = Kv { key, text: s, kids: Vec::new() };
                            stack.last_mut().unwrap().kids.push(kv);
                        }
                    }
                }
                '{' => stack.push(Kv { key: key.take().unwrap_or_default(), ..Kv::default() }),
                '}' if stack.len() > 1 => {
                    let kv = stack.pop().unwrap();
                    stack.last_mut().unwrap().kids.push(kv);
                }
                '/' if it.peek() == Some(&'/') => {
                    it.by_ref().find(|&c| c == '\n');
                }
                _ => {}
            }
        }
        while stack.len() > 1 {
            let kv = stack.pop().unwrap();
            stack.last_mut().unwrap().kids.push(kv);
        }
        stack.pop().unwrap()
    }

    /// Follows `path` through the tree; a missing node reads as an empty one.
    pub fn at(&self, path: &[&str]) -> &Kv {
        path.iter().fold(self, |kv, name| kv.kids.iter().find(|k| k.key.eq_ignore_ascii_case(name)).unwrap_or(&NONE))
    }
}
