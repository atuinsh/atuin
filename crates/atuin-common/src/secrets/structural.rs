//! Credentials recognised by where they sit rather than by a format of their own: a private key's
//! armour, a URL's password, an `Authorization` header, a value assigned to a name like
//! `DB_PASSWORD` or `"api_key"`. Several follow
//! [gitleaks](https://github.com/gitleaks/gitleaks/blob/master/config/gitleaks.toml) (MIT).
//!
//! These only redact: unlike the formats in the parent module and in `vendors`, they don't decide
//! what history keeps (`secrets_filter`). A value that is plainly not a credential -- a placeholder
//! (`${TOKEN}`, `<password>`, `changeme`), a type (`token: String`), a number -- is left as it is
//! (see [`is_placeholder`] and [`is_word`]).

#[cfg(test)]
use super::REDACTED;
#[cfg(test)]
use super::tests::Test;
use super::{Literals, Pattern};

/// Where a word starts: at a word boundary, or just past an escaped newline or tab (`\n` in JSON
/// text), where there is none.
macro_rules! word_start {
    () => {
        r"(?:(?-u:\b)|\\[nrt])"
    };
}

/// The words a name ends with when it holds a credential, as an environment variable spells them.
macro_rules! env_secret_name {
    () => {
        concat!(
            word_start!(),
            r"[A-Z0-9_]*(?:SECRET|TOKEN|PASSWORD|PASSWD|PASSPHRASE|_PWD|API_?KEY|APIKEY|PRIVATE_KEY|ACCESS_KEY|SECRET_KEY|CREDENTIALS?|AUTH)S?(?-u:\b)"
        )
    };
}

/// The same, as code, JSON and config files spell them (`apiKey`, `"client_secret"`,
/// `db.password`). Not `auth` alone (`"auth": "required"`) nor `tokens` (`max_tokens`).
macro_rules! code_secret_name {
    () => {
        r"(?i-u:[\w.-]*?(?:passw(?:or)?d|passphrase|secret|api[_-]?key|private[_-]?key|access[_-]?key|(?:auth|access|refresh|bearer|id|session)[_-]?token|token))"
    };
}

/// An assignment's separator: `=`, `:`, `:=`, `=>`, `?=`, with a closing quote or `]` before it.
macro_rules! separator {
    () => {
        r#"["'\]]?[ \t]*(?::=|=>|\?=|[=:])[ \t]*"#
    };
}

/// A quoted value of at least six characters, quotes included.
macro_rules! quoted {
    () => {
        r#""(?:[^"\\\n]|\\.){6,}"|'[^'\n]{6,}'"#
    };
}

pub(super) static STRUCTURAL_PATTERNS: &[Pattern] = &[
    // gitleaks private-key; the armour lines stay, so it still says what was there. A key cut off
    // before its end line (clipped output) loses the rest.
    Pattern {
        name: "Private key",
        regex: r"-----BEGIN[ A-Z0-9_-]{0,100}PRIVATE KEY(?: BLOCK)?-----(?<secret>(?s:.+?))(?:-----END[ A-Z0-9_-]{0,100}PRIVATE KEY(?: BLOCK)?-----|\z)",
        prefilter: None,
        literals: Literals::None,
        #[cfg(test)]
        tests: &[
            Test {
                input: concat!(
                    "-----BEGIN OPENSSH PRIVATE ",
                    "KEY-----\nb3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQ\nAAAAAAAAAB\n-----END \
                     OPENSSH PRIVATE KEY-----"
                ),
                redacted: "-----BEGIN OPENSSH PRIVATE KEY-----****-----END OPENSSH PRIVATE \
                           KEY-----",
            },
            // Escaped, in JSON.
            Test {
                input: concat!(
                    "-----BEGIN RSA PRIVATE ",
                    "KEY-----\\nMIIEowIBAAKCAQEA7\\n-----END RSA PRIVATE KEY-----"
                ),
                redacted: "-----BEGIN RSA PRIVATE KEY-----****-----END RSA PRIVATE KEY-----",
            },
        ],
    },
    // gitleaks jwt
    Pattern {
        name: "JSON web token",
        regex: concat!(
            word_start!(),
            r"(?<secret>eyJ[A-Za-z0-9_-]{10,}\.eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,})"
        ),
        prefilter: None,
        literals: Literals::None,
        #[cfg(test)]
        tests: &[Test {
            input: concat!(
                "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9",
                ".eyJzdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U"
            ),
            redacted: REDACTED,
        }],
    },
    Pattern {
        name: "Bearer token",
        regex: concat!(word_start!(), r"(?i-u:bearer)[ \t]+(?<secret>[A-Za-z0-9._~+/-]{16,}=*)"),
        prefilter: None,
        literals: Literals::None,
        #[cfg(test)]
        tests: &[Test {
            input: "Authorization: Bearer 8f2d0c1e9b7a4f6e8d2c",
            redacted: "Authorization: Bearer ****",
        }],
    },
    Pattern {
        name: "Authorization header",
        regex: r#"(?i-u:\bauthorization)["']?[ \t]*[:=][ \t]*["']?(?i-u:basic|token)[ \t]+(?<secret>[A-Za-z0-9._~+/-]{8,}=*)"#,
        prefilter: None,
        literals: Literals::None,
        #[cfg(test)]
        tests: &[Test {
            input: "-H 'Authorization: Basic dXNlcjpodW50ZXIy'",
            redacted: "-H 'Authorization: Basic ****'",
        }],
    },
    // The whole value goes, because any of a header's cookies can be the session. A value without
    // `name=` is a cookie jar's path or not a cookie at all.
    Pattern {
        name: "Cookie",
        regex: concat!(
            r#"(?:"#,
            word_start!(),
            r#"(?i-u:cookie)["']?[ \t]*:|(?-u:\bcurl\b)[^\n]*?[ \t](?:-b|--cookie)[= \t]+\\?["'])"#,
            r#"[ \t\["']*(?<secret>[^\s=;"'\\]+=(?:\\?")?(?:=\\?"|\\?";|[^\r\n"'\\]){16,})"#
        ),
        prefilter: None,
        literals: Literals::None,
        #[cfg(test)]
        tests: &[
            Test {
                input: "> Cookie: theme=dark; session=8f2d0c1e9b7a4f6e8d2c\n",
                redacted: "> Cookie: ****\n",
            },
            Test {
                input: "< set-cookie: sid=8f2d0c1e9b7a4f6e8d2c; Path=/\n",
                redacted: "< set-cookie: ****\n",
            },
            Test {
                input: "curl -b 'sid=8f2d0c1e9b7a4f6e8d2c' https://x.test",
                redacted: "curl -b '****' https://x.test",
            },
            Test {
                input: "> Cookie: a=\"8f2d0c1e9b7a4f6e\"; sid=\"8f2d0c1e9b7a4f6e8d2c\"; b=c\n",
                redacted: "> Cookie: ****\n",
            },
            Test {
                input: r#"> Cookie: theme=dark; sid="8f2d0c1e9b7a4f6e8d2c""#,
                redacted: r#"> Cookie: ****""#,
            },
            Test {
                input: r#""Cookie: sid=\"8f2d0c1e9b7a4f6e8d2c\"\r\nb""#,
                redacted: r#""Cookie: ****\"\r\nb""#,
            },
            // Escaped, in JSON.
            Test {
                input: r#""a\r\nCookie: sid=8f2d0c1e9b7a4f6e8d2c\r\nb""#,
                redacted: r#""a\r\nCookie: ****\r\nb""#,
            },
            Test {
                input: "curl -b /home/me/.cache/cookies.txt https://x.test",
                redacted: "curl -b /home/me/.cache/cookies.txt https://x.test",
            },
            Test {
                input: "cookie = request.cookies.get('session_identifier')",
                redacted: "cookie = request.cookies.get('session_identifier')",
            },
            Test {
                input: "> Cookie: theme=dark\n",
                redacted: "> Cookie: theme=dark\n",
            },
        ],
    },
    // An unquoted value ends with its shell word, so the rest of the command stays.
    Pattern {
        name: "Unquoted curl cookie",
        regex: r#"(?-u:\bcurl\b)[^\n]*?[ \t](?:-b|--cookie)[= \t]+(?<secret>[^\s=;"'\\]+=[^\s;"'\\]{16,})"#,
        prefilter: None,
        literals: Literals::None,
        #[cfg(test)]
        tests: &[Test {
            input: "curl -b sid=8f2d0c1e9b7a4f6e8d2c https://x.test",
            redacted: "curl -b **** https://x.test",
        }],
    },
    // `Authorization` and `Proxy-Authorization` are redacted by their schemes above.
    Pattern {
        name: "Credential header",
        regex: concat!(
            word_start!(),
            r#"(?i-u:api-key|x-(?:[a-z0-9]+-)*(?:apikey|auth|token|secret))["']?[ \t]*:[ \t"']*"#,
            r#"(?<secret>[^\s"'\\${<](?:[,;][^\s"'\\]|[^\s"'\\,;]){11,})"#
        ),
        prefilter: None,
        literals: Literals::None,
        #[cfg(test)]
        tests: &[
            Test {
                input: "> X-Api-Key: 8f2d0c1e9b7a4f6e8d2c\n",
                redacted: "> X-Api-Key: ****\n",
            },
            Test {
                input: "curl -H 'X-Vault-Token: 8f2d0c1e9b7a4f6e8d2c' https://x.test",
                redacted: "curl -H 'X-Vault-Token: ****' https://x.test",
            },
            Test {
                input: "> X-Api-Key: a!8f2d0c1e9b7a4f6e8d2c\n",
                redacted: "> X-Api-Key: ****\n",
            },
            Test {
                input: "> X-Api-Key: a,8f2d0c1e9b7a4f6e8d2c\n",
                redacted: "> X-Api-Key: ****\n",
            },
            Test {
                input: "> x-api-key: 8f2d0c1e9b7a4f6e8d2c, b",
                redacted: "> x-api-key: ****, b",
            },
            Test {
                input: "x-api-key: $API_KEY_VALUE_FROM_ENV",
                redacted: "x-api-key: $API_KEY_VALUE_FROM_ENV",
            },
        ],
    },
    Pattern {
        name: "Credential URL parameter",
        regex: r#"[?&](?i-u:[a-z0-9_-]*(?:api[_-]?key|token|secret|passw(?:or)?d))=(?<secret>[^\s&"'\\<>`#${][^\s&"'\\<>`#]{11,})"#,
        prefilter: None,
        literals: Literals::None,
        #[cfg(test)]
        tests: &[
            Test {
                input: "https://api.test/v1?a=1&access_token=8f2d0c1e9b7a4f6e8d2c&b=2",
                redacted: "https://api.test/v1?a=1&access_token=****&b=2",
            },
            Test {
                input: "https://api.test/v1?password=ab$8f2d0c1e9b7a4f6e8d2c",
                redacted: "https://api.test/v1?password=****",
            },
            Test {
                input: "https://api.test/v1?api_key=%2F8f2d0c1e9b7a4f6e8d2c",
                redacted: "https://api.test/v1?api_key=****",
            },
            Test {
                input: "https://api.test/v1?password=%DB_PASSWORD_VALUE%",
                redacted: "https://api.test/v1?password=%DB_PASSWORD_VALUE%",
            },
            Test {
                input: "https://api.test/v1?api_key=${API_KEY_VALUE}",
                redacted: "https://api.test/v1?api_key=${API_KEY_VALUE}",
            },
            Test {
                input: "https://example.test/search?q=token&page=2",
                redacted: "https://example.test/search?q=token&page=2",
            },
        ],
    },
    // gitleaks curl-auth-user
    Pattern {
        name: "curl user password",
        regex: r#"(?-u:\bcurl\b)[^\n]*?[ \t](?:-u|--user)(?:=|[ \t]+)["']?[^:\s"']*:(?<secret>[^\s"']+)"#,
        prefilter: None,
        literals: Literals::None,
        #[cfg(test)]
        tests: &[Test {
            input: "curl -u admin:hunter2 https://example.com",
            redacted: "curl -u admin:**** https://example.com",
        }],
    },
    // A URL's userinfo: postgres://user:pass@host, redis://:pass@host, https://u:p@h.
    Pattern {
        name: "URL password",
        regex: r#"(?-u:\b)(?i-u:[a-z][a-z0-9+.-]{1,31})://[^\s/?#@"'`<>:]*:(?<secret>[^\s/?#@"'`<>]+)@"#,
        prefilter: None,
        literals: Literals::None,
        #[cfg(test)]
        tests: &[
            Test {
                input: "DATABASE_URL=postgres://app:s3cr3t-pw@db.internal:5432/app",
                redacted: "DATABASE_URL=postgres://app:****@db.internal:5432/app",
            },
            Test {
                input: "redis://:hunter22@localhost:6379/0",
                redacted: "redis://:****@localhost:6379/0",
            },
            Test {
                input: "postgres://app:123456@db/app",
                redacted: "postgres://app:****@db/app",
            },
        ],
    },
    // A connection string's `password=` (keyword DSNs, JDBC and ODBC strings, query strings).
    Pattern {
        name: "Connection string password",
        regex: r#"(?:^|[?&;\s-])(?i-u:password|pwd)=(?<secret>"[^"\n]*"|'[^'\n]*'|[^&;\s"'`]*[^&;\s"'`,])"#,
        prefilter: None,
        literals: Literals::None,
        #[cfg(test)]
        tests: &[
            Test {
                input: "host=db user=app password=hunter22 dbname=app",
                redacted: "host=db user=app password=**** dbname=app",
            },
            Test {
                input: "Server=db;User Id=sa;Password=Hunter2!;",
                redacted: "Server=db;User Id=sa;Password=****;",
            },
            Test {
                input: "mysql -u root --password=hunter db",
                redacted: "mysql -u root --password=**** db",
            },
        ],
    },
    // AWS's own files and commands spell the name in lowercase (`aws configure set
    // aws_secret_access_key ...`); the value is a key's 40 characters, so a space can separate them.
    Pattern {
        name: "AWS secret access key setting",
        regex: r#"(?i-u:aws_secret_access_key)["']?(?:[ \t]*[:=][ \t]*|[ \t]+)["']?(?<secret>[A-Za-z0-9/+]{40,})"#,
        prefilter: None,
        literals: Literals::None,
        #[cfg(test)]
        tests: &[Test {
            input: "aws configure set aws_secret_access_key \
                    wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
            redacted: "aws configure set aws_secret_access_key ****",
        }],
    },
    // gitleaks twilio-api-key: only redacted, as `SK` and 32 hex digits is too plain a shape to
    // keep a command out of history.
    Pattern {
        name: "Twilio API key",
        regex: concat!(word_start!(), r"(?<secret>SK[0-9a-fA-F]{32})(?-u:\b)"),
        prefilter: None,
        literals: Literals::None,
        #[cfg(test)]
        tests: &[Test {
            input: concat!("SK", "0f9e8d7c6b5a49382716051f2e3d4c5b"),
            redacted: REDACTED,
        }],
    },
];

/// Values assigned to a name a credential is kept under. A value of one of these that is a word
/// (see [`is_word`]) is kept too.
pub(super) static NAMED_PATTERNS: &[Pattern] = &[
    Pattern {
        name: "Credential variable",
        regex: concat!(
            env_secret_name!(),
            separator!(),
            r#"(?<secret>"#,
            quoted!(),
            r#"|[^\s"'`,;)\]}{(<>]{6,})"#
        ),
        prefilter: None,
        literals: Literals::None,
        #[cfg(test)]
        tests: &[
            Test {
                input: "export GITHUB_TOKEN=4f1c0e7d9b2a",
                redacted: "export GITHUB_TOKEN=****",
            },
            Test {
                input: "DB_PASSWORD: \"correct horse 9\"",
                redacted: "DB_PASSWORD: ****",
            },
            Test {
                input: "DB_PASSWORD=123456",
                redacted: "DB_PASSWORD=****",
            },
            Test {
                input: "ADMIN_PASSWORD=Violetmeadow",
                redacted: "ADMIN_PASSWORD=****",
            },
            Test {
                input: "PRIVATE_KEY_PASSPHRASE=hunter2xyz",
                redacted: "PRIVATE_KEY_PASSPHRASE=****",
            },
            // A reference, not a value.
            Test {
                input: "OPENAI_API_KEY=${OPENAI_API_KEY}",
                redacted: "OPENAI_API_KEY=${OPENAI_API_KEY}",
            },
        ],
    },
    Pattern {
        name: "Credential key",
        regex: concat!(
            r#"(?:^|[^A-Za-z0-9_.-])["']?"#,
            code_secret_name!(),
            separator!(),
            r#"(?<secret>"#,
            quoted!(),
            ")"
        ),
        prefilter: None,
        literals: Literals::None,
        #[cfg(test)]
        tests: &[
            Test {
                input: r#"{"client_secret": "a8f3kq0z7x1m", "client_id": "app"}"#,
                redacted: r#"{"client_secret": ****, "client_id": "app"}"#,
            },
            Test {
                input: "const apiKey = 'live-9f8e7d6c';",
                redacted: "const apiKey = ****;",
            },
            Test {
                input: r#"{"private_key_passphrase": "a8f3kq0z7x1m"}"#,
                redacted: r#"{"private_key_passphrase": ****}"#,
            },
            Test {
                input: r#"{"password": "<password>"}"#,
                redacted: r#"{"password": "<password>"}"#,
            },
            // A word, quoted, is a literal.
            Test {
                input: r#"{"password": "violetmeadow"}"#,
                redacted: r#"{"password": ****}"#,
            },
        ],
    },
    // A password given on the command line apart from its flag (`docker login --password ...`):
    // quoted, or holding more than letters, as prose (`the --password flag`) and a help's
    // placeholder (`--password TEXT`, `--password string`) don't. `--password=...` is redacted as
    // a connection string's `password=`.
    Pattern {
        name: "Password flag",
        regex: concat!(
            r#"(?:^|[ \t])--passw(?:or)?d[ \t]+(?<secret>"(?:[^"\\\n]|\\.)*"|'[^'\n]*'"#,
            r#"|\\"(?:[^"\\\n]|\\[^"])*\\""#,
            r#"|(?:[^\s"'\\<>\[{()|&;`-][^\s"'\\|&;<>()`]*?)?"#,
            r#"[^A-Za-z\s"'\\.,:;()\[\]{}<>|&`-][^\s"'\\|&;<>()`]*)(?:[\s"';&|)\\]|\z)"#
        ),
        prefilter: None,
        literals: Literals::None,
        #[cfg(test)]
        tests: &[
            Test {
                input: "docker login -u me --password hunter2xyz r.io",
                redacted: "docker login -u me --password **** r.io",
            },
            Test {
                input: "docker login -u me --password 'hunter 2' r.io",
                redacted: "docker login -u me --password **** r.io",
            },
        ],
    },
    // YAML, `.env`, INI and `.properties` lines: an unquoted value to the end of the line. Also
    // such a line in a patch (`+`; a `-` is part of the name).
    Pattern {
        name: "Credential setting",
        regex: concat!(
            r#"(?m)^\+?[ \t]*(?:-[ \t]+)?["']?"#,
            code_secret_name!(),
            r#"["']?[ \t]*[:=][ \t]*(?<secret>[^\s"'#|>&*!{}\[\],=][^\n#="]*?)[ \t]*$"#
        ),
        prefilter: None,
        literals: Literals::None,
        #[cfg(test)]
        tests: &[
            Test {
                input: "database:\n  password: hunter2\n  host: db",
                redacted: "database:\n  password: ****\n  host: db",
            },
            Test {
                input: "\nspring.datasource.password=s3cret!\n",
                redacted: "\nspring.datasource.password=****\n",
            },
            Test {
                input: "\n  private_key_passphrase: hunter2xyz\n",
                redacted: "\n  private_key_passphrase: ****\n",
            },
            // A struct's field, not a setting.
            Test {
                input: "    token: String,",
                redacted: "    token: String,",
            },
            Test {
                input: "\npassword: violetmeadow\n",
                redacted: "\npassword: ****\n",
            },
            Test {
                input: "\n+  password: hunter2xyz\n",
                redacted: "\n+  password: ****\n",
            },
        ],
    },
    // Such a line in JSON text: just past an escaped newline, and ending at the next one, the
    // string's end, or, clipped, the line's.
    Pattern {
        name: "Credential setting in JSON text",
        regex: concat!(
            r#"(?m)\\n\+?(?:[ \t]|\\t)*(?:-[ \t]+)?["']?"#,
            code_secret_name!(),
            r#"["']?[ \t]*[:=][ \t]*(?<secret>[^\s"'#|>&*!{}\[\],=\\](?:[^\n#="\\]|\\(?:[^rn]|\z))*?)"#,
            r#"[ \t]*(?:\\[rn]|"|$)"#
        ),
        prefilter: None,
        literals: Literals::None,
        #[cfg(test)]
        tests: &[
            Test {
                input: r#""a:\n  password: hunter2xyz\n""#,
                redacted: r#""a:\n  password: ****\n""#,
            },
            Test {
                input: r#""a\npassword: ab\"cd\"""#,
                redacted: r#""a\npassword: ****""#,
            },
            Test {
                input: r#""a:\n\tpassword: hunter2xyz""#,
                redacted: r#""a:\n\tpassword: ****""#,
            },
        ],
    },
];

/// Values a structural pattern finds that are plainly not credentials: references to one
/// (`$TOKEN`, `${{ secrets.X }}`, `os.environ[...]`), documentation's stand-ins (`<password>`,
/// `changeme`, `xxxx`), the marker itself, and numbers.
pub(super) fn is_placeholder(value: &str) -> bool {
    let value = value.trim().trim_matches(|c| c == '"' || c == '\'' || c == '\\').trim();
    if value.is_empty() {
        return true;
    }
    let lower = value.to_ascii_lowercase();
    let reference = ["$", "%", "{{", "os.environ", "process.env", "env.", "env(", "env[", "getenv"];
    if reference.iter().any(|r| lower.starts_with(r)) && !is_percent_encoded(value) {
        return true;
    }
    if value.len() > 2
        && value.starts_with('<')
        && value.ends_with('>')
        && value[1..value.len() - 1].chars().all(|c| c.is_ascii_alphabetic() || "_- ".contains(c))
    {
        return true;
    }
    let first = value.chars().next().unwrap_or(' ');
    if value.len() >= 3 && "*x.-•".contains(first) && value.chars().all(|c| c == first) {
        return true;
    }
    const STAND_INS: &[&str] = &[
        "changeme",
        "change_me",
        "change-me",
        "example",
        "password",
        "passwd",
        "secret",
        "token",
        "your_password",
        "your-password",
        "yourpassword",
        "your_token",
        "your_api_key",
        "redacted",
        "placeholder",
        "dummy",
        "undefined",
        "required",
        "optional",
    ];
    if STAND_INS.contains(&lower.as_str()) {
        return true;
    }
    false
}

/// Whether a value starts with a URL's percent escape. A value that also ends with `%` is a
/// Windows variable reference, even when its name starts with two hex digits.
fn is_percent_encoded(value: &str) -> bool {
    let hex = |i| value.as_bytes().get(i).is_some_and(u8::is_ascii_hexdigit);
    value.starts_with('%') && !value.ends_with('%') && hex(1) && hex(2)
}

/// [`is_placeholder`], or, unquoted, a type: what a name's value in code is far more often than
/// a credential (`token: String,`, `Option<String>`, `typing.Optional[str]`, `str`). A quoted
/// value is a literal, and a credential whatever it looks like; so is a number or a word.
pub(super) fn is_word(value: &str) -> bool {
    const TYPES: &[&str] = &[
        "str", "string", "bool", "boolean", "int", "integer", "number", "float", "any", "object",
        "bytes", "char", "none", "null", "nil", "true", "false",
    ];
    let value = value.trim();
    if is_placeholder(value) {
        return true;
    }
    if value.starts_with(['"', '\'']) || value.chars().any(|c| c.is_ascii_digit()) {
        return false;
    }
    value.contains(['<', '>', '[', ']', '&', ':', '(', ')', '{', '}', ',', ';'])
        || TYPES.contains(&value.to_ascii_lowercase().as_str())
}
