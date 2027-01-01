//! 公开 runtime API 元数据 registry。
//!
//! LSP 补全、签名、语义检查和 API 参考生成都只从这里读取；运行时双向同步
//! 测试保证所有公开全局内建与 `std` 导出都在 registry 中且没有幽灵条目。

/// 由 VM 为每个程序或模块注入、但不是可调用 builtin 的全局值。
pub const PREDEFINED_GLOBALS: &[(&str, &str)] = &[(
    "__package__",
    "str __package__ — current package name (`\"__main__\"` for the entry program)",
)];

pub const BUILTINS: &[(&str, &str)] = &[
    ("true", "bool true"),
    ("false", "bool false"),
    ("none", "empty value"),
    ("print", "print(*values, end: text = \"\\n\")"),
    ("len", "len(x)"),
    ("str", "str(x)"),
    ("repr", "repr(x)"),
    ("eval", "eval(ast)"),
    ("quote", "quote(hygienic_names, placeholders, body)"),
    (
        "quote_token",
        "quote_token(hygienic_names, placeholders, tokens)",
    ),
    ("eval_token", "eval_token(tokens)"),
    ("ast_struct", "ast_struct(ast)"),
    ("type", "type(x)"),
    ("convert", "convert(T, x)"),
    ("isinstance", "isinstance(x, T)"),
    ("hash", "hash(x)"),
    ("copy", "copy(x)"),
    ("deepcopy", "deepcopy(x)"),
    ("id", "id(x)"),
    ("iter", "iter(xs)"),
    ("next", "next(it)"),
    ("input", "input([prompt])"),
    ("int", "int(x)"),
    ("dict", "dict(...)"),
    ("rational", "rational(n, d)"),
    ("floatstring", "floatstring(n)"),
    ("now", "now()"),
    ("gc", "gc()"),
    ("exit", "exit([code])"),
    ("help", "help(x)"),
    ("extern", "extern(...)"),
    ("std", "standard library"),
];

/// Keyword-only arguments accepted by global builtins, with their required runtime type.
pub const BUILTIN_KEYWORDS: &[(&str, &str, &str)] = &[("print", "end", "text")];

pub const STD_MODULES: &[&str] = &[
    "math",
    "io",
    "format",
    "iter",
    "dict",
    "ast",
    "tokens",
    "decos",
    "typing",
    "functional",
    "collections",
    "time",
    "sync",
    "async",
    "text",
    "path",
    "package",
    "fs",
    "os",
    "json",
    "test",
    "debug",
    "random",
    "re",
    "hash",
    "exceptions",
    "language",
    "http",
    "log",
    "net",
    "sqlite",
    "encoding",
    "csv",
    "toml",
    "yaml",
    "xml",
    "variants",
    "archive",
    "bin",
    "cli",
    "console",
    "process",
    "uri",
    "secrets",
    "uuid",
];

/// `(module, export)`。`module == ""` 表示 `std` 根上的名字。
pub const STD_EXPORTS: &[(&str, &str)] = &[
    ("http", "listen"),
    ("http", "listen_tls"),
    ("archive", "gzip"),
    ("archive", "gunzip"),
    ("archive", "zip"),
    ("archive", "zip_list"),
    ("archive", "zip_read"),
    ("archive", "tar"),
    ("archive", "tar_list"),
    ("archive", "tar_read"),
    ("bin", "pack"),
    ("bin", "unpack"),
    ("bin", "calcsize"),
    ("cli", "parse"),
    ("cli", "args"),
    ("console", "style"),
    ("console", "strip_ansi"),
    ("console", "width"),
    ("process", "run"),
    ("process", "capture"),
    ("process", "args"),
    ("process", "exit"),
    ("uri", "encode"),
    ("uri", "decode"),
    ("uri", "query_encode"),
    ("uri", "query_decode"),
    ("secrets", "bytes"),
    ("secrets", "hex"),
    ("secrets", "token"),
    ("uuid", "v4"),
    ("uuid", "is_valid"),
    ("uuid", "normalize"),
    ("", "concat"),
    ("variants", "Result"),
    ("variants", "Option"),
    ("variants", "Either"),
    ("math", "sin"),
    ("math", "cos"),
    ("math", "tan"),
    ("math", "asin"),
    ("math", "acos"),
    ("math", "atan"),
    ("math", "atan2"),
    ("math", "sinh"),
    ("math", "cosh"),
    ("math", "tanh"),
    ("math", "sqrt"),
    ("math", "cbrt"),
    ("math", "abs"),
    ("math", "floor"),
    ("math", "ceil"),
    ("math", "round"),
    ("math", "trunc"),
    ("math", "pow"),
    ("math", "log"),
    ("math", "log2"),
    ("math", "log10"),
    ("math", "exp"),
    ("math", "hypot"),
    ("math", "min"),
    ("math", "max"),
    ("math", "clamp"),
    ("math", "gcd"),
    ("math", "lcm"),
    ("math", "sign"),
    ("math", "mod"),
    ("math", "degrees"),
    ("math", "radians"),
    ("math", "is_integer"),
    ("math", "is_rational"),
    ("math", "range"),
    ("math", "divmod"),
    ("math", "pi"),
    ("math", "e"),
    ("math", "tau"),
    ("math", "inf"),
    ("math", "-inf"),
    ("math", "nan"),
    ("io", "read_file"),
    ("io", "write_file"),
    ("io", "append_file"),
    ("io", "read_bytes"),
    ("io", "write_bytes"),
    ("io", "write_line"),
    ("io", "eprint"),
    ("io", "read_line"),
    ("io", "exists"),
    ("io", "remove"),
    ("format", "format"),
    ("format", "join"),
    ("format", "format_num"),
    ("format", "pad"),
    ("format", "indent"),
    ("iter", "iter"),
    ("iter", "next"),
    ("iter", "to_list"),
    ("iter", "to_set"),
    ("iter", "enumerate"),
    ("iter", "chain"),
    ("iter", "map"),
    ("iter", "filter"),
    ("iter", "zip"),
    ("iter", "take"),
    ("iter", "skip"),
    ("iter", "drop"),
    ("iter", "fold"),
    ("iter", "count"),
    ("iter", "find"),
    ("iter", "any"),
    ("iter", "all"),
    ("iter", "repeat"),
    ("iter", "cycle"),
    ("iter", "accumulate"),
    ("iter", "pairwise"),
    ("iter", "zip_longest"),
    ("iter", "flat_map"),
    ("dict", "keys"),
    ("dict", "values"),
    ("dict", "items"),
    ("dict", "get"),
    ("dict", "from_items"),
    ("dict", "from_list"),
    ("dict", "update"),
    ("dict", "merge"),
    ("dict", "invert"),
    ("dict", "setdefault"),
    ("ast", "parse"),
    ("ast", "unparse"),
    ("ast", "walk"),
    ("ast", "ast_clone"),
    ("ast", "ast_type_convert"),
    ("ast", "ast_call"),
    ("ast", "ast_macro_call"),
    ("ast", "ast_vec_push"),
    ("ast", "ast_vec_extend"),
    ("tokens", "ident"),
    ("tokens", "keyword"),
    ("tokens", "num"),
    ("tokens", "text"),
    ("tokens", "op"),
    ("tokens", "punct"),
    ("tokens", "newline"),
    ("tokens", "kind"),
    ("tokens", "value"),
    ("tokens", "line"),
    ("tokens", "column"),
    ("tokens", "is_ident"),
    ("tokens", "is_keyword"),
    ("tokens", "is_literal"),
    ("tokens", "is_op"),
    ("tokens", "is_punct"),
    ("tokens", "is_newline"),
    ("tokens", "split_commas"),
    ("tokens", "split_by"),
    ("tokens", "group_brackets"),
    ("tokens", "find"),
    ("tokens", "trim"),
    ("tokens", "concat"),
    ("tokens", "lex"),
    ("tokens", "parse"),
    ("tokens", "unparse"),
    ("tokens", "len"),
    ("tokens", "get"),
    ("decos", "log"),
    ("decos", "once"),
    ("decos", "memoize"),
    ("decos", "timer"),
    ("decos", "debug"),
    ("decos", "retry"),
    ("decos", "validate"),
    ("decos", "catch"),
    ("decos", "deprecated"),
    ("decos", "trace"),
    ("decos", "singleton"),
    ("typing", "Union"),
    ("typing", "Maybe"),
    ("typing", "Optional"),
    ("typing", "Tuple"),
    ("typing", "Callable"),
    ("typing", "Covariant"),
    ("typing", "Contravariant"),
    ("typing", "Invariant"),
    ("typing", "Never"),
    ("typing", "Literal"),
    ("typing", "fields_of"),
    ("typing", "protocol_of"),
    ("typing", "isinstance"),
    ("functional", "map"),
    ("functional", "filter"),
    ("functional", "zip"),
    ("functional", "reduce"),
    ("functional", "compose"),
    ("functional", "partial"),
    ("functional", "identity"),
    ("functional", "const"),
    ("functional", "flip"),
    ("collections", "sorted"),
    ("collections", "reversed"),
    ("collections", "min"),
    ("collections", "max"),
    ("collections", "sum"),
    ("collections", "all"),
    ("collections", "any"),
    ("collections", "unique"),
    ("collections", "first"),
    ("collections", "last"),
    ("collections", "nth"),
    ("collections", "flatten"),
    ("collections", "chunk"),
    ("collections", "count"),
    ("collections", "group_by"),
    ("collections", "counter"),
    ("collections", "partition"),
    ("collections", "window"),
    ("time", "now"),
    ("time", "now_ms"),
    ("time", "monotonic"),
    ("time", "sleep"),
    ("time", "sleep_ms"),
    ("time", "format"),
    ("time", "parse"),
    ("time", "utc_parts"),
    ("time", "parts"),
    ("time", "local_offset"),
    ("time", "duration"),
    ("time", "add"),
    ("time", "diff"),
    ("sync", "Channel"),
    ("sync", "Mutex"),
    ("sync", "RWMutex"),
    ("sync", "RwLock"),
    ("sync", "WaitGroup"),
    ("sync", "Semaphore"),
    ("sync", "Once"),
    ("sync", "Barrier"),
    ("sync", "Cond"),
    ("sync", "Atomic"),
    ("sync", "yield"),
    ("async", "gather"),
    ("async", "join_all"),
    ("async", "race"),
    ("async", "par_map"),
    ("async", "par_each"),
    ("async", "taskgroup"),
    ("async", "with_timeout"),
    ("async", "workers"),
    ("async", "Stream"),
    ("async", "stream"),
    ("async", "stream_of"),
    ("async", "stream_from_gen"),
    ("async", "stream_map"),
    ("async", "stream_filter"),
    ("async", "stream_take"),
    ("text", "Text"),
    ("text", "Bytes"),
    ("text", "Builder"),
    ("text", "upper"),
    ("text", "lower"),
    ("text", "strip"),
    ("text", "split"),
    ("text", "contains"),
    ("text", "replace"),
    ("text", "join"),
    ("text", "from_bytes"),
    ("text", "len"),
    ("text", "byte_len"),
    ("text", "is_empty"),
    ("text", "trim"),
    ("text", "trim_start"),
    ("text", "trim_end"),
    ("text", "lstrip"),
    ("text", "rstrip"),
    ("text", "split_ws"),
    ("text", "split_once"),
    ("text", "rsplit_once"),
    ("text", "rsplit"),
    ("text", "lines"),
    ("text", "chars"),
    ("text", "codepoints"),
    ("text", "from_chars"),
    ("text", "from_codepoints"),
    ("text", "to_bytes"),
    ("text", "ord"),
    ("text", "chr"),
    ("text", "startswith"),
    ("text", "endswith"),
    ("text", "find"),
    ("text", "rfind"),
    ("text", "count"),
    ("text", "replace_n"),
    ("text", "removeprefix"),
    ("text", "removesuffix"),
    ("text", "substring"),
    ("text", "slice"),
    ("text", "repeat"),
    ("text", "reverse"),
    ("text", "capitalize"),
    ("text", "title"),
    ("text", "swapcase"),
    ("text", "center"),
    ("text", "ljust"),
    ("text", "rjust"),
    ("text", "zfill"),
    ("text", "partition"),
    ("text", "rpartition"),
    ("text", "cmp"),
    ("text", "is_alpha"),
    ("text", "is_alnum"),
    ("text", "is_digit"),
    ("text", "is_space"),
    ("text", "is_lower"),
    ("text", "is_upper"),
    ("text", "is_ascii"),
    ("path", "join"),
    ("path", "basename"),
    ("path", "dirname"),
    ("path", "extension"),
    ("path", "stem"),
    ("path", "is_absolute"),
    ("path", "abspath"),
    ("path", "normalize"),
    ("path", "splitext"),
    ("package", "id"),
    ("package", "data_dir"),
    ("package", "cache_dir"),
    ("package", "temp_dir"),
    ("fs", "exists"),
    ("fs", "is_file"),
    ("fs", "is_dir"),
    ("fs", "list_dir"),
    ("fs", "read_text"),
    ("fs", "write_text"),
    ("fs", "read_bytes"),
    ("fs", "write_bytes"),
    ("fs", "mkdir"),
    ("fs", "mkdir_all"),
    ("fs", "remove"),
    ("fs", "remove_dir"),
    ("fs", "rename"),
    ("fs", "copy"),
    ("os", "getenv"),
    ("os", "setenv"),
    ("os", "args"),
    ("os", "cwd"),
    ("os", "chdir"),
    ("os", "name"),
    ("os", "exit"),
    ("os", "run"),
    ("os", "capture"),
    ("json", "parse"),
    ("json", "stringify"),
    ("json", "parse_file"),
    ("json", "dump"),
    ("test", "assert_eq"),
    ("test", "assert_true"),
    ("test", "assert_false"),
    ("test", "assert_ne"),
    ("test", "assert_contains"),
    ("test", "assert_approx"),
    ("test", "assert_raises"),
    ("test", "each"),
    ("test", "tmp_dir"),
    ("debug", "traceback"),
    ("debug", "format_tb"),
    ("debug", "print_tb"),
    ("debug", "format_exception"),
    ("debug", "type_name"),
    ("debug", "breakpoint"),
    ("random", "randint"),
    ("random", "random"),
    ("random", "randstring"),
    ("random", "choice"),
    ("random", "shuffle"),
    ("random", "sample"),
    ("random", "seed"),
    ("re", "compile"),
    ("re", "search"),
    ("re", "findall"),
    ("re", "sub"),
    ("re", "split"),
    ("hash", "md5"),
    ("hash", "sha256"),
    ("hash", "sha512"),
    ("hash", "hmac"),
    ("exceptions", "bases"),
    ("exceptions", "chain"),
    ("exceptions", "tree"),
    ("language", "C"),
    #[cfg(feature = "python")]
    ("language", "Python"),
    ("http", "get"),
    ("http", "post"),
    ("http", "put"),
    ("http", "delete"),
    ("http", "patch"),
    ("http", "head"),
    ("http", "request"),
    ("http", "serve"),
    ("http", "serve_tls"),
    ("log", "debug"),
    ("log", "info"),
    ("log", "warn"),
    ("log", "error"),
    ("log", "set_level"),
    ("log", "get_level"),
    ("net", "listen"),
    ("net", "listen_tls"),
    ("net", "bind_udp"),
    ("net", "ws_connect"),
    ("net", "ws_connect_tls"),
    ("net", "ws_accept"),
    ("net", "connect"),
    ("net", "connect_tls"),
    ("sqlite", "open"),
    ("encoding", "base64_encode"),
    ("encoding", "base64_decode"),
    ("encoding", "hex_encode"),
    ("encoding", "hex_decode"),
    ("encoding", "url_encode"),
    ("encoding", "url_decode"),
    ("encoding", "gzip_encode"),
    ("encoding", "gzip_decode"),
    ("csv", "parse"),
    ("csv", "stringify"),
    ("toml", "parse"),
    ("toml", "stringify"),
    ("yaml", "parse"),
    ("yaml", "stringify"),
    ("xml", "parse"),
    ("xml", "stringify"),
];

/// 常见 `std.*` 调用签名，供参数提示使用。名字必须与运行时导出一致。
pub const STD_SIGS: &[(&str, &str, &str)] = &[
    ("http", "listen", "std.http.listen(port) -> HttpServer"),
    (
        "http",
        "listen_tls",
        "std.http.listen_tls(port, cert, key) -> HttpServer",
    ),
    ("", "concat", "std.concat(...)"),
    ("math", "sin", "std.math.sin(x)"),
    ("math", "cos", "std.math.cos(x)"),
    ("math", "tan", "std.math.tan(x)"),
    ("math", "asin", "std.math.asin(x)"),
    ("math", "acos", "std.math.acos(x)"),
    ("math", "atan", "std.math.atan(x)"),
    ("math", "atan2", "std.math.atan2(y, x)"),
    ("math", "sinh", "std.math.sinh(x)"),
    ("math", "cosh", "std.math.cosh(x)"),
    ("math", "tanh", "std.math.tanh(x)"),
    ("math", "sqrt", "std.math.sqrt(x)"),
    ("math", "cbrt", "std.math.cbrt(x)"),
    ("math", "abs", "std.math.abs(x)"),
    ("math", "floor", "std.math.floor(x)"),
    ("math", "ceil", "std.math.ceil(x)"),
    ("math", "round", "std.math.round(x)"),
    ("math", "trunc", "std.math.trunc(x)"),
    ("math", "pow", "std.math.pow(x, exp)"),
    ("math", "log", "std.math.log(x)"),
    ("math", "log2", "std.math.log2(x)"),
    ("math", "log10", "std.math.log10(x)"),
    ("math", "exp", "std.math.exp(x)"),
    ("math", "hypot", "std.math.hypot(a, b)"),
    ("math", "min", "std.math.min(value, *values)"),
    ("math", "max", "std.math.max(value, *values)"),
    ("math", "clamp", "std.math.clamp(x, lo, hi)"),
    ("math", "gcd", "std.math.gcd(a, b)"),
    ("math", "lcm", "std.math.lcm(a, b)"),
    ("math", "sign", "std.math.sign(x)"),
    ("math", "mod", "std.math.mod(a, b)"),
    ("math", "degrees", "std.math.degrees(x)"),
    ("math", "radians", "std.math.radians(x)"),
    ("math", "range", "std.math.range(start, end, step?)"),
    ("math", "divmod", "std.math.divmod(a, b)"),
    ("iter", "iter", "std.iter.iter(iterable) -> Iterator"),
    ("iter", "next", "std.iter.next(iterator, default?) -> any"),
    ("iter", "to_list", "std.iter.to_list(iterable) -> list"),
    ("iter", "to_set", "std.iter.to_set(iterable) -> set"),
    (
        "iter",
        "enumerate",
        "std.iter.enumerate(iterable) -> Iterator",
    ),
    ("iter", "chain", "std.iter.chain(*iterables) -> Iterator"),
    (
        "iter",
        "map",
        "std.iter.map(iterable, callable) -> Iterator",
    ),
    (
        "iter",
        "filter",
        "std.iter.filter(iterable, callable) -> Iterator",
    ),
    ("iter", "zip", "std.iter.zip(*iterables) -> Iterator"),
    ("iter", "take", "std.iter.take(iterable, count) -> Iterator"),
    ("iter", "skip", "std.iter.skip(iterable, count) -> Iterator"),
    ("iter", "drop", "std.iter.drop(iterable, count) -> Iterator"),
    (
        "iter",
        "fold",
        "std.iter.fold(iterable, initial, callable) -> any",
    ),
    ("iter", "count", "std.iter.count(iterable) -> int"),
    ("iter", "find", "std.iter.find(iterable, predicate) -> any"),
    ("iter", "any", "std.iter.any(iterable, predicate) -> bool"),
    ("iter", "all", "std.iter.all(iterable, predicate) -> bool"),
    (
        "iter",
        "repeat",
        "std.iter.repeat(value, count?) -> Iterator",
    ),
    ("iter", "cycle", "std.iter.cycle(iterable) -> Iterator"),
    (
        "iter",
        "accumulate",
        "std.iter.accumulate(iterable, callable?, initial?) -> Iterator",
    ),
    (
        "iter",
        "pairwise",
        "std.iter.pairwise(iterable) -> Iterator",
    ),
    (
        "iter",
        "zip_longest",
        "std.iter.zip_longest(*iterables, fillvalue = none) -> Iterator",
    ),
    (
        "iter",
        "flat_map",
        "std.iter.flat_map(iterable, callable) -> Iterator",
    ),
    ("io", "read_file", "std.io.read_file(path)"),
    ("io", "write_file", "std.io.write_file(path, text)"),
    ("io", "append_file", "std.io.append_file(path, text)"),
    ("io", "read_bytes", "std.io.read_bytes(path)"),
    ("io", "write_bytes", "std.io.write_bytes(path, data)"),
    ("format", "format", "std.format.format(fmt, *args)"),
    ("format", "join", "std.format.join(sep, parts)"),
    ("json", "parse", "std.json.parse(text)"),
    ("json", "stringify", "std.json.stringify(value)"),
    ("http", "get", "std.http.get(url, opts?)"),
    ("http", "post", "std.http.post(url, body, opts?)"),
    ("http", "put", "std.http.put(url, body, opts?)"),
    ("http", "delete", "std.http.delete(url, opts?)"),
    ("http", "patch", "std.http.patch(url, body, opts?)"),
    ("http", "head", "std.http.head(url, opts?)"),
    ("http", "request", "std.http.request(method, url, opts?)"),
    ("http", "serve", "std.http.serve(port, handler)"),
    (
        "http",
        "serve_tls",
        "std.http.serve_tls(port, handler, cert, key)",
    ),
    ("log", "debug", "std.log.debug(...)"),
    ("log", "info", "std.log.info(...)"),
    ("log", "warn", "std.log.warn(...)"),
    ("log", "error", "std.log.error(...)"),
    ("log", "set_level", "std.log.set_level(name)"),
    ("log", "get_level", "std.log.get_level()"),
    ("net", "listen", "std.net.listen(port)"),
    ("net", "listen_tls", "std.net.listen_tls(port, cert, key)"),
    ("net", "bind_udp", "std.net.bind_udp(port)"),
    ("net", "ws_connect", "std.net.ws_connect(host, port, path?)"),
    (
        "net",
        "ws_connect_tls",
        "std.net.ws_connect_tls(host, port, path?)",
    ),
    ("net", "ws_accept", "std.net.ws_accept(conn)"),
    ("net", "connect", "std.net.connect(host, port)"),
    ("net", "connect_tls", "std.net.connect_tls(host, port)"),
    ("sqlite", "open", "std.sqlite.open(path)"),
    ("fs", "read_text", "std.fs.read_text(path)"),
    ("fs", "write_text", "std.fs.write_text(path, text)"),
    ("fs", "read_bytes", "std.fs.read_bytes(path)"),
    ("fs", "write_bytes", "std.fs.write_bytes(path, data)"),
    ("fs", "exists", "std.fs.exists(path)"),
    ("fs", "is_file", "std.fs.is_file(path)"),
    ("fs", "is_dir", "std.fs.is_dir(path)"),
    ("fs", "list_dir", "std.fs.list_dir(path)"),
    ("fs", "mkdir", "std.fs.mkdir(path)"),
    ("fs", "mkdir_all", "std.fs.mkdir_all(path)"),
    ("fs", "remove", "std.fs.remove(path)"),
    ("fs", "remove_dir", "std.fs.remove_dir(path)"),
    ("fs", "rename", "std.fs.rename(from, to)"),
    ("fs", "copy", "std.fs.copy(from, to)"),
    ("path", "join", "std.path.join(*parts)"),
    ("package", "id", "std.package.id()"),
    ("package", "data_dir", "std.package.data_dir()"),
    ("package", "cache_dir", "std.package.cache_dir()"),
    ("package", "temp_dir", "std.package.temp_dir()"),
    ("os", "getenv", "std.os.getenv(name)"),
    ("os", "setenv", "std.os.setenv(name, value)"),
    ("os", "args", "std.os.args()"),
    ("os", "exit", "std.os.exit(code?)"),
    ("os", "cwd", "std.os.cwd()"),
    ("os", "chdir", "std.os.chdir(path)"),
    ("os", "name", "std.os.name()"),
    ("os", "run", "std.os.run(command, args?)"),
    ("os", "capture", "std.os.capture(command, args?)"),
    ("time", "sleep", "std.time.sleep(seconds)"),
    ("time", "sleep_ms", "std.time.sleep_ms(ms)"),
    ("time", "format", "std.time.format(secs, fmt, tz?)"),
    ("time", "parse", "std.time.parse(text, fmt, tz?)"),
    ("time", "utc_parts", "std.time.utc_parts(secs)"),
    ("time", "parts", "std.time.parts(secs, tz?)"),
    ("time", "local_offset", "std.time.local_offset()"),
    ("time", "now", "std.time.now()"),
    ("time", "now_ms", "std.time.now_ms()"),
    ("time", "monotonic", "std.time.monotonic()"),
    ("time", "duration", "std.time.duration(seconds)"),
    ("time", "add", "std.time.add(timestamp, seconds)"),
    ("time", "diff", "std.time.diff(later, earlier)"),
    ("sync", "Channel", "std.sync.Channel(capacity?)"),
    ("sync", "Mutex", "std.sync.Mutex(value)"),
    ("sync", "RWMutex", "std.sync.RWMutex(value)"),
    ("sync", "RwLock", "std.sync.RwLock(value)"),
    ("sync", "WaitGroup", "std.sync.WaitGroup(count?)"),
    ("sync", "Semaphore", "std.sync.Semaphore(permits)"),
    ("sync", "Once", "std.sync.Once()"),
    ("sync", "Barrier", "std.sync.Barrier(parties)"),
    ("sync", "Cond", "std.sync.Cond()"),
    ("sync", "Atomic", "std.sync.Atomic(value)"),
    ("sync", "yield", "std.sync.yield()"),
    ("async", "taskgroup", "std.async.taskgroup()"),
    ("async", "with_timeout", "std.async.with_timeout(seconds)"),
    ("async", "gather", "std.async.gather(tasks)"),
    ("async", "join_all", "std.async.join_all(tasks)"),
    ("async", "race", "std.async.race(tasks)"),
    ("async", "par_map", "std.async.par_map(iterable, callable)"),
    (
        "async",
        "par_each",
        "std.async.par_each(iterable, callable)",
    ),
    ("async", "workers", "std.async.workers()"),
    ("async", "Stream", "std.async.Stream(capacity?)"),
    ("async", "stream", "std.async.stream(capacity?)"),
    ("async", "stream_of", "std.async.stream_of(iterable)"),
    (
        "async",
        "stream_from_gen",
        "std.async.stream_from_gen(generator)",
    ),
    (
        "async",
        "stream_map",
        "std.async.stream_map(stream, callable)",
    ),
    (
        "async",
        "stream_filter",
        "std.async.stream_filter(stream, predicate)",
    ),
    (
        "async",
        "stream_take",
        "std.async.stream_take(stream, count)",
    ),
    ("test", "each", "std.test.each(name, rows, fn)"),
    ("test", "tmp_dir", "std.test.tmp_dir()"),
    ("debug", "traceback", "std.debug.traceback()"),
    ("debug", "format_tb", "std.debug.format_tb(traceback)"),
    ("debug", "print_tb", "std.debug.print_tb(traceback)"),
    (
        "debug",
        "format_exception",
        "std.debug.format_exception(exception)",
    ),
    ("debug", "type_name", "std.debug.type_name(value)"),
    ("debug", "breakpoint", "std.debug.breakpoint()"),
    ("random", "randint", "std.random.randint(lo, hi)"),
    ("random", "random", "std.random.random()"),
    ("random", "randstring", "std.random.randstring(length?)"),
    ("random", "choice", "std.random.choice(iterable)"),
    ("random", "shuffle", "std.random.shuffle(list)"),
    ("random", "sample", "std.random.sample(iterable, count)"),
    ("random", "seed", "std.random.seed(value?)"),
    ("text", "split", "std.text.split(s, sep)"),
    ("text", "replace", "std.text.replace(s, old, new)"),
    ("re", "search", "std.re.search(pattern, text)"),
    (
        "encoding",
        "base64_encode",
        "std.encoding.base64_encode(data)",
    ),
    (
        "encoding",
        "base64_decode",
        "std.encoding.base64_decode(text)",
    ),
    ("encoding", "gzip_encode", "std.encoding.gzip_encode(data)"),
    ("encoding", "gzip_decode", "std.encoding.gzip_decode(data)"),
    ("toml", "parse", "std.toml.parse(text)"),
    ("toml", "stringify", "std.toml.stringify(value)"),
    ("yaml", "parse", "std.yaml.parse(text)"),
    ("yaml", "stringify", "std.yaml.stringify(value)"),
    ("csv", "parse", "std.csv.parse(text)"),
    ("csv", "stringify", "std.csv.stringify(rows)"),
    ("xml", "parse", "std.xml.parse(text)"),
    ("xml", "stringify", "std.xml.stringify(doc)"),
    // 默认按显示串排序；传入 key 回调后按回调返回值比较（数字按数值）。
    (
        "collections",
        "sorted",
        "std.collections.sorted(items, key?)",
    ),
    ("collections", "min", "std.collections.min(items, key?)"),
    ("collections", "max", "std.collections.max(items, key?)"),
    ("bin", "pack", "std.bin.pack(fmt, *values)"),
    ("bin", "unpack", "std.bin.unpack(fmt, data)"),
    ("bin", "calcsize", "std.bin.calcsize(fmt)"),
];

/// `std.sqlite.open` / `std.net.*` 返回句柄上的方法。
pub const HANDLE_MEMBERS: &[(&str, &[(&str, &str)])] = &[
    (
        "C",
        &[
            (
                "callback_bridge",
                "callback_bridge(options?) -> CallbackBridge",
            ),
            ("callback", "callback(callable, arg_types, ret_type)"),
            ("callback_free", "callback_free(id)"),
        ],
    ),
    (
        "CallbackBridge",
        &[
            (
                "callback",
                "callback(callable, arg_types, ret_type, options)",
            ),
            ("run", "run()"),
            ("running", "running() -> bool"),
            ("close", "close()"),
            ("errors", "errors() -> list"),
        ],
    ),
    (
        "HttpServer",
        &[
            ("address", "address() -> text"),
            ("serve", "serve(handler)"),
            ("close", "close()"),
        ],
    ),
    (
        "SqliteDb",
        &[
            ("execute", "execute(sql, params?)"),
            ("query", "query(sql, params?)"),
            ("execute_batch", "execute_batch(sql)"),
            ("begin", "begin()"),
            ("commit", "commit()"),
            ("rollback", "rollback()"),
            ("in_transaction", "in_transaction()"),
            ("close", "close()"),
        ],
    ),
    (
        "Listener",
        &[
            ("accept", "accept()"),
            ("addr", "addr()"),
            ("close", "close()"),
        ],
    ),
    (
        "Conn",
        &[
            ("read", "read(n?)"),
            ("write", "write(data)"),
            ("peer", "peer()"),
            ("close", "close()"),
        ],
    ),
    (
        "UdpSock",
        &[
            ("send_to", "send_to(data, host, port)"),
            ("recv_from", "recv_from()"),
            ("addr", "addr()"),
            ("close", "close()"),
        ],
    ),
    (
        "Ws",
        &[
            ("send", "send(data)"),
            ("recv", "recv()"),
            ("close", "close()"),
        ],
    ),
];

pub fn std_export_sig(module: &str, name: &str) -> Option<String> {
    std_signature(module, name).map(|signature| signature.label)
}

pub fn std_signature(module: &str, name: &str) -> Option<Signature> {
    if module == "language"
        && let Some(method) = name.strip_prefix("C.")
    {
        let label = handle_member_sig("C", method)?;
        return Some(Signature::parse(&format!("std.language.C.{label}")));
    }
    let mut signature =
        if let Some((_, _, label)) = STD_SIGS.iter().find(|(m, n, _)| *m == module && *n == name) {
            Signature::parse(label)
        } else if is_std_export(module, name) {
            Signature::parse(&if module.is_empty() {
                format!("std.{name}(...)")
            } else {
                format!("std.{module}.{name}(...)")
            })
        } else {
            return None;
        };
    signature.positional_range = STD_ARITY
        .iter()
        .find(|(m, n, _, _)| *m == module && *n == name)
        .map(|(_, _, min, max)| (*min, *max));
    Some(signature)
}

/// `std` 根上一个可见名字：要么是子模块，要么是根导出。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StdRootItem {
    Module(&'static str),
    Export(&'static str),
}

/// 在静态模块表中查找已知子模块名（不含 `std.` 前缀）。
#[must_use]
pub fn known_std_module(name: &str) -> Option<&'static str> {
    STD_MODULES.iter().copied().find(|&m| m == name)
}

/// 在静态导出表中查找已知导出名；命中时返回表里的 `&'static str`。
#[must_use]
pub fn known_std_export(module: &str, name: &str) -> Option<&'static str> {
    STD_EXPORTS
        .iter()
        .find(|(m, e)| *m == module && *e == name)
        .map(|(_, e)| *e)
}

/// `path` 形如 `std.<module>` 且为已知模块时，返回该模块的静态名。
///
/// 处理 `import std.math`、成员访问 `std.math.sin` 等路径解析。
#[must_use]
pub fn std_module(path: &str) -> Option<&'static str> {
    let m = path.strip_prefix("std.")?;
    if m.is_empty() || m.contains('.') {
        return None;
    }
    known_std_module(m)
}

/// `module == ""` 时表示 `std` 根上的导出（如 `std.concat`）。
#[must_use]
pub fn is_std_export(module: &str, name: &str) -> bool {
    known_std_export(module, name).is_some()
}

/// `std` 根上可见名字的归属（`import std.{ x }` / `std.<name>`）。
#[must_use]
pub fn std_root_item(name: &str) -> Option<StdRootItem> {
    if let Some(m) = known_std_module(name) {
        return Some(StdRootItem::Module(m));
    }
    known_std_export("", name).map(StdRootItem::Export)
}

/// `std.<module>[.<export>]` 路径的统一拆解。
///
/// `std.math` → `("math", None)`，`std.math.sin` → `("math", Some("sin"))`，
/// `std` 本身或非 std 前缀返回 `None`。不做已知性校验——
/// 调用方按需配合 [`std_module`] / [`is_std_export`] 判断。
#[must_use]
pub fn split_std_spec(spec: &str) -> Option<(&str, Option<&str>)> {
    let rest = spec.strip_prefix("std.")?;
    match rest.split_once('.') {
        Some((m, e)) => Some((m, Some(e))),
        None => Some((rest, None)),
    }
}

/// import spec 是否指向内置 `std` 模块（而非磁盘上的用户模块）。
#[must_use]
pub fn is_std_spec(spec: &str) -> bool {
    spec == "std" || spec.starts_with("std.")
}

pub fn std_export_doc(module: &str, name: &str) -> String {
    std_export_sig(module, name).unwrap_or_else(|| format!("std.{module}.{name}"))
}

pub fn handle_members(ty: &str) -> &'static [(&'static str, &'static str)] {
    HANDLE_MEMBERS
        .iter()
        .find(|(n, _)| *n == ty)
        .map(|(_, m)| *m)
        .unwrap_or(&[])
}

pub fn handle_member_sig(ty: &str, method: &str) -> Option<&'static str> {
    handle_members(ty)
        .iter()
        .find(|(n, _)| *n == method)
        .map(|(_, s)| *s)
}

/// `std.sqlite.open` → `SqliteDb` 等调用结果类型名。
pub fn std_call_type(path: &str) -> Option<&'static str> {
    match path {
        "std.http.listen" | "std.http.listen_tls" => Some("HttpServer"),
        "std.language.C.callback_bridge" | "C.callback_bridge" => Some("CallbackBridge"),
        "std.sqlite.open" => Some("SqliteDb"),
        "std.net.listen" | "std.net.listen_tls" => Some("Listener"),
        "std.net.connect" | "std.net.connect_tls" => Some("Conn"),
        "std.net.bind_udp" => Some("UdpSock"),
        "std.net.ws_connect" | "std.net.ws_connect_tls" | "std.net.ws_accept" => Some("Ws"),
        _ => None,
    }
}

pub fn handle_method_result(ty: &str, method: &str) -> Option<&'static str> {
    match (ty, method) {
        ("C", "callback_bridge") => Some("CallbackBridge"),
        ("Listener", "accept") => Some("Conn"),
        _ => None,
    }
}

pub fn std_module_doc(module: &str) -> String {
    format!("std.{module} — standard library submodule")
}

/// 全局内建的静态参数范围。非可调用值或未知动态入口返回 `None`。
pub fn builtin_arity(name: &str) -> Option<(usize, Option<usize>)> {
    let sig = BUILTINS
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, sig)| *sig)?;
    parse_sig_arity(sig)
}

/// `std` 导出的静态参数范围。特殊范围和签名都属于本 registry。
pub fn std_arity(module: &str, export: &str) -> Option<(usize, Option<usize>)> {
    std_signature(module, export)?.arity()
}

/// 无法仅由展示签名表达的参数范围。`None` max 表示无上限。
const STD_ARITY: &[(&str, &str, usize, Option<usize>)] = &[
    ("http", "listen", 1, Some(2)),
    ("http", "listen_tls", 3, Some(4)),
    ("math", "range", 1, Some(3)),
    ("math", "min", 1, None),
    ("math", "max", 1, None),
    ("iter", "chain", 1, None),
    ("iter", "zip", 2, None),
    ("iter", "zip_longest", 1, None),
    ("net", "listen", 1, Some(2)),
    ("net", "listen_tls", 3, Some(4)),
    ("net", "bind_udp", 1, Some(2)),
    ("net", "ws_connect", 2, Some(3)),
    ("net", "ws_connect_tls", 2, Some(3)),
    ("http", "serve", 2, Some(3)),
    ("http", "serve_tls", 4, Some(5)),
    ("log", "debug", 0, None),
    ("log", "info", 0, None),
    ("log", "warn", 0, None),
    ("log", "error", 0, None),
    ("format", "format", 1, None),
    ("path", "join", 0, None),
    ("io", "write_line", 0, None),
    ("io", "eprint", 0, None),
    ("io", "read_line", 0, Some(1)),
    ("text", "split", 1, Some(3)),
    ("dict", "get", 2, Some(3)),
    ("dict", "merge", 0, None),
    ("time", "format", 2, Some(3)),
    ("time", "parse", 2, Some(3)),
    ("time", "parts", 1, Some(2)),
    ("time", "sleep", 0, Some(1)),
    ("time", "sleep_ms", 0, Some(1)),
];

fn parse_sig_arity(sig: &str) -> Option<(usize, Option<usize>)> {
    Signature::parse(sig).arity()
}

/// Structured view of the registry's canonical signature notation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Parameter {
    pub name: String,
    pub optional: bool,
    pub variadic: bool,
    pub keyword_only: bool,
    /// 参数在签名 `label` 中的字节起始位置（已去掉首尾空白）。
    pub start: usize,
    /// 参数在签名 `label` 中的字节结束位置（不含）。
    pub end: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Signature {
    pub label: String,
    pub parameters: Vec<Parameter>,
    pub returns: Option<String>,
    /// Opaque `...` and non-callable entries must not imply a fixed arity.
    pub dynamic: bool,
    pub positional_range: Option<(usize, Option<usize>)>,
}

impl Signature {
    pub fn parse(label: &str) -> Self {
        let mut result = Self {
            label: label.to_string(),
            parameters: Vec::new(),
            returns: None,
            dynamic: false,
            positional_range: None,
        };
        let Some((start, end)) = label.find('(').zip(label.rfind(')')) else {
            result.dynamic = true;
            return result;
        };
        result.returns = label[end + 1..]
            .trim()
            .strip_prefix("->")
            .map(|s| s.trim().to_string());
        let mut depth = 0usize;
        let mut quote = None;
        let mut escaped = false;
        let mut part_start = start + 1;
        let mut keyword_only = false;
        for (offset, c) in label[start + 1..=end].char_indices() {
            let index = start + 1 + offset;
            if let Some(q) = quote {
                if escaped {
                    escaped = false;
                } else if c == '\\' {
                    escaped = true;
                } else if c == q {
                    quote = None;
                }
                continue;
            }
            if c == '\'' || c == '"' {
                quote = Some(c);
                continue;
            }
            if index != end {
                match c {
                    '(' | '[' | '{' => depth += 1,
                    ')' | ']' | '}' => depth = depth.saturating_sub(1),
                    _ => {}
                }
            }
            if (c == ',' && depth == 0) || index == end {
                let part = label[part_start..index].trim();
                if !part.is_empty() {
                    let raw = &label[part_start..index];
                    let trimmed_start = part_start + raw.len() - raw.trim_start().len();
                    let variadic = part.starts_with('*');
                    let dynamic = part == "...";
                    result.dynamic |= dynamic;
                    result.parameters.push(Parameter {
                        name: part
                            .trim_start_matches('[')
                            .trim_start_matches('*')
                            .split([':', '=', '?', ']'])
                            .next()
                            .unwrap_or(part)
                            .trim()
                            .to_string(),
                        optional: variadic
                            || dynamic
                            || part.starts_with('[')
                            || part.ends_with('?')
                            || part.contains('='),
                        variadic: variadic || dynamic,
                        keyword_only,
                        start: trimmed_start,
                        end: trimmed_start + part.len(),
                    });
                    keyword_only |= variadic;
                }
                part_start = index + 1;
            }
        }
        result
    }

    pub fn arity(&self) -> Option<(usize, Option<usize>)> {
        if let Some(range) = self.positional_range {
            return Some(range);
        }
        if self.dynamic {
            return None;
        }
        let positional: Vec<_> = self.parameters.iter().filter(|p| !p.keyword_only).collect();
        let min = positional.iter().filter(|p| !p.optional).count();
        let max = (!positional.iter().any(|p| p.variadic)).then_some(positional.len());
        Some((min, max))
    }
}

/// Deterministic reference table; prose documentation remains hand maintained.
pub fn reference_markdown() -> String {
    let mut rows: Vec<_> = BUILTINS
        .iter()
        .filter(|(_, s)| s.contains('('))
        .map(|(_, s)| Signature::parse(s))
        .chain(STD_EXPORTS.iter().filter_map(|(m, n)| std_signature(m, n)))
        .chain(HANDLE_MEMBERS.iter().flat_map(|(ty, methods)| {
            methods
                .iter()
                .map(move |(_, sig)| Signature::parse(&format!("{ty}.{sig}")))
        }))
        .collect();
    rows.sort_by(|a, b| a.label.cmp(&b.label));
    let mut output = String::from(
        "# API signatures\n\nGenerated by `cargo run --bin api-reference`. Do not edit this table manually.\n\n| Signature | Positional arguments | Return |\n| --- | --- | --- |\n",
    );
    for sig in rows {
        let arity = sig.arity().map_or_else(
            || "dynamic".to_string(),
            |(min, max)| {
                format!(
                    "{min}..{}",
                    max.map_or_else(|| "*".to_string(), |n| n.to_string())
                )
            },
        );
        output.push_str(&format!(
            "| `{}` | {} | {} |\n",
            sig.label.replace('|', "\\|"),
            arity,
            sig.returns.as_deref().unwrap_or("runtime-defined")
        ));
    }
    output
}

pub struct Snippet {
    pub label: &'static str,
    pub insert: &'static str,
    pub detail: &'static str,
}

pub const SNIPPETS: &[Snippet] = &[
    Snippet {
        label: "func",
        insert: "func ${1:name}($2) {\n    $0\n}",
        detail: "function",
    },
    Snippet {
        label: "struct",
        insert: "struct ${1:Name} {\n    $0\n}",
        detail: "struct",
    },
    Snippet {
        label: "if",
        insert: "if ($1) {\n    $0\n}",
        detail: "if block",
    },
    Snippet {
        label: "for",
        insert: "for (${1:x} in $2) {\n    $0\n}",
        detail: "for loop",
    },
    Snippet {
        label: "match",
        insert: "match $1 {\n    case $2 {\n        $0\n    }\n}",
        detail: "match",
    },
    Snippet {
        label: "try",
        insert: "try {\n    $1\n} catch ${2:e} {\n    $0\n}",
        detail: "try/catch",
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn std_path_helpers_roundtrip_known_names() {
        assert_eq!(std_module("std.math"), Some("math"));
        assert_eq!(std_module("std"), None);
        assert_eq!(std_module("std.math.sin"), None);
        assert_eq!(known_std_export("math", "sin"), Some("sin"));
        assert!(is_std_export("math", "sin"));
        assert!(!is_std_export("math", "no_such_fn"));
        assert_eq!(std_root_item("math"), Some(StdRootItem::Module("math")));
        assert_eq!(split_std_spec("std.math.sin"), Some(("math", Some("sin"))));
        assert_eq!(split_std_spec("std.math"), Some(("math", None)));
        assert_eq!(split_std_spec("std"), None);
        assert!(is_std_spec("std"));
        assert!(is_std_spec("std.math"));
        assert!(!is_std_spec("math"));
    }

    #[test]
    fn std_root_item_distinguishes_module_and_export() {
        assert_eq!(std_root_item("concat"), Some(StdRootItem::Export("concat")));
        assert_eq!(std_root_item("fs"), Some(StdRootItem::Module("fs")));
        assert_eq!(std_root_item("definitely_not_real"), None);
    }
}
