// ทดสอบ src/shell.rs บน Windows: cargo run --release
extern crate alloc;
#[path = "../../../src/shell.rs"]
#[allow(dead_code)]
mod shell;
use shell::*;

fn main() {
    let pieces = |l: &str| split(l).map(|v| v.iter().map(|p| format!("{:?} {}", p.link, p.text)).collect::<Vec<_>>());
    let ok = |l: &str, want: &[&str]| assert_eq!(pieces(l).unwrap(), want, "{l}");
    ok("ls", &["Then ls"]);
    ok("", &[]);
    ok("cd docs && ls ; pwd", &["Then cd docs", "And ls", "Then pwd"]);
    ok("a||b&&c;", &["Then a", "Or b", "And c"]);
    ok("echo 'a && b' && echo \"c ; d\"", &["Then echo 'a && b'", "And echo \"c ; d\""]);
    ok(r"echo a\;b ; ls", &[r"Then echo a\;b", "Then ls"]);
    ok("ls | grep x && echo y", &["Then ls | grep x", "And echo y"]);
    ok("sleep 1 & ls", &["Then sleep 1 & ls"]);
    ok("(cd a; ls) && echo $(a; b) `c; d`", &["Then (cd a; ls)", "And echo $(a; b) `c; d`"]);
    ok("echo สวัสดี && ls", &["Then echo สวัสดี", "And ls"]);
    for bad in ["&& ls", "ls &&", "ls || ", "a ; ; b", "echo 'x", ";"] {
        assert!(split(bad).is_err(), "{bad}");
    }
    assert_eq!(join(&split("a && b || c ; d").unwrap()), "a && b || c ; d");
    for s in ["for i in 1 2; do echo $i; done", "X=1; echo $X", "if true; then ls; fi", "(ls)", "export A=b", "[ -f x ] && ls"] {
        assert!(is_script(s), "{s}");
    }
    for s in ["ls", "echo a=b", "format c", "./x=1", "2=3", "forty"] {
        assert!(!is_script(s), "{s}");
    }
    let tree = |dir: &str| -> Vec<(String, bool)> {
        let l: &[(&str, bool)] = match dir {
            "" | "." => &[("docs", true), ("b.txt", false), ("a.txt", false), (".hidden.txt", false), ("My File.txt", false), ("ก.txt", false), ("x1", false), ("x2", false), ("src", true), ("a[1]", false)],
            "docs" => &[("one.md", false), ("two.md", false), ("sub", true)],
            "src" => &[("one.rs", false), ("sub", true)],
            "/" => &[("etc", true), ("tmp", true)],
            _ => &[],
        };
        l.iter().map(|(n, d)| (n.to_string(), *d)).collect()
    };
    let var = |n: &str| match n { "HOME" => "/home/tom".to_string(), "S" => "a *".to_string(), _ => String::new() };
    let ex = |a: &str, want: &[&str]| assert_eq!(expand(&words(a, var), tree), want, "{a}");
    ex("$HOME ${HOME}x \"$HOME/a b\" '$HOME' $5 $ \\$HOME", &["/home/tom", "/home/tomx", "/home/tom/a b", "$HOME", "$5", "$", "$HOME"]);
    ex("$S $NOTHING end", &["a *", "end"]);
    ex("*.txt", &["My File.txt", "a.txt", "b.txt", "ก.txt"]);
    ex("-r *.txt end", &["-r", "My File.txt", "a.txt", "b.txt", "ก.txt", "end"]);
    ex(".*", &[".hidden.txt"]);
    ex("'*.txt' \"*\" \\*", &["*.txt", "*", "*"]);
    ex("x? x[12] x[!1] x[3-9]", &["x1", "x2", "x1", "x2", "x2", "x[3-9]"]);
    ex("nothing*", &["nothing*"]);
    ex("docs/*.md", &["docs/one.md", "docs/two.md"]);
    ex("*/one.*", &["docs/one.md", "src/one.rs"]);
    ex("*/sub/*", &["*/sub/*"]);
    ex("/*", &["/etc", "/tmp"]);
    ex("a[1]", &["a[1]"]);
    ex("a\\[1]", &["a[1]"]);
    ex("\"My File.txt\" My\\ File.txt 'a'b''", &["My File.txt", "My File.txt", "ab"]);
    ex("\"\"", &[""]);
    ex("[", &["["]);
    assert_eq!(redirect("ls -l > a.txt"), ("ls -l", Some((false, "a.txt"))));
    assert_eq!(redirect("echo 'a > b' >> c d"), ("echo 'a > b'", Some((true, "c d"))));
    assert_eq!(redirect("echo a"), ("echo a", None));
    // ชื่อยาวกับ * เยอะ ๆ ต้องไม่ช้า
    let t = std::time::Instant::now();
    let long = vec![("a".repeat(250), false)];
    expand(&words(&format!("{}b", "a*".repeat(40)), var), |_| long.clone());
    assert!(t.elapsed().as_millis() < 200);
    // บรรทัดมั่ว ๆ ต้องไม่ล่ม
    let (mut seed, letters) = (7u64, ["a", " ", "'", "\"", "\\", ";", "&", "|", "*", "?", "[", "]", "!", "-", "/", ".", ">", "(", ")", "ไ", "`", "="]);
    for _ in 0..300_000 {
        let mut s = String::new();
        for _ in 0..12 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            s.push_str(letters[(seed >> 33) as usize % letters.len()]);
        }
        if let Ok(p) = split(&s) { assert_eq!(split(&join(&p)).map(|q| q.len()), Ok(p.len()), "{s}"); }
        expand(&words(&s, var), tree);
        redirect(&s);
        is_script(&s);
    }
    println!("all shell tests passed");
}
