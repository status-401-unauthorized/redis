# Read-only Redis Functions in JSONPath filters

RedisJSON can invoke **user-defined read-only Redis Functions** from JSONPath
filter expressions (`?(…)`) and from projection expressions used by
`JSON.GET` / `JSON.MGET` / `JSON.RESP`.

Calls are performed with the Redis **`FCALL_RO`** command, so the function is
restricted to read-only operations (the same rules as calling `FCALL_RO`
directly from a client).

## Motivation

Built-in filter functions (`length`, `match`, `search`, `sum`, …) cover common
cases, but applications often need domain-specific predicates — for example
"is this SKU active in our catalog?", "does this email match a blocklist stored
in Redis?", or "normalize and compare this string".

Instead of extending the JSONPath grammar for every use case, you can implement
the logic once as a Redis Function and reference it by name inside the path.

## Requirements

- Redis **7.0+** (Functions / `FCALL_RO`)
- A RedisJSON build that includes this feature
- The function library loaded with `FUNCTION LOAD` (or restored from RDB/AOF)

## How it works

1. The JSONPath engine evaluates built-in functions first (`length`, `match`, …).
2. If the function name is **not** a built-in, RedisJSON issues:

   ```text
   FCALL_RO <function-name> 0 <arg0-json> <arg1-json> …
   ```

   - `numkeys` is always **`0`**. Keys are **not** passed; only evaluated
     argument values are supplied in `ARGV`.
   - Each argument is the JSON encoding of the already-evaluated filter term
     (number, string, boolean, null, array, or object).

3. The function's return value is converted back into a filter term and used in
   comparisons / logical operators / projections. Lua `true`/`false` may arrive
   as RESP integers `1`/`0` (classic RESP2 path); those compare equal to JSON
   booleans `true`/`false`, so `my_pred(@.x) == true` works as expected.

4. If `FCALL_RO` fails (missing function, runtime error, attempted write under
   the read-only restriction, …), the **JSON command aborts** with an error
   whose message includes `FCALL_RO` and the function name.

## Registering a function

Example library (`mylib`) with a predicate and a numeric helper.

**Important:** functions must declare the `no-writes` flag so they are eligible
for `FCALL_RO`. Without it, Redis rejects the call with
`Can not execute a script with write flag using *_ro command`.

```lua
#!lua name=mylib

-- Return true when the numeric ARGV[1] is even.
redis.register_function{
  function_name='is_even',
  callback=function(keys, args)
    local n = tonumber(args[1])
    if not n then return redis.error_reply('is_even: not a number') end
    return n % 2 == 0
  end,
  flags={'no-writes'}
}

-- Return age * 10 as an integer score.
redis.register_function{
  function_name='score',
  callback=function(keys, args)
    local age = tonumber(args[1])
    if not age then return redis.error_reply('score: not a number') end
    return math.floor(age * 10)
  end,
  flags={'no-writes'}
}

-- ARGV[1] is a JSON array string; ARGV[2] is a JSON string (with quotes).
-- Return true when the tag is present in the array.
redis.register_function{
  function_name='has_tag',
  callback=function(keys, args)
    local tags = cjson.decode(args[1])
    local tag = cjson.decode(args[2])
    for _, t in ipairs(tags) do
      if t == tag then return true end
    end
    return false
  end,
  flags={'no-writes'}
}
```

Load it:

```text
FUNCTION LOAD "#!lua name=mylib\n..."
```

(Use `FUNCTION LOAD REPLACE` when iterating on the library during development.)

## Usage examples

Assume:

```text
JSON.SET doc $ '{"items":[{"n":1},{"n":2},{"n":3},{"n":4}],"people":[{"age":3},{"age":5},{"age":7}],"rows":[{"tags":["a","b"]}]}'
```

### Filter with a boolean predicate

```text
JSON.GET doc '$.items[?(is_even(@.n) == true)]'
```

Returns the elements whose `n` is even (`2` and `4`).

### Filter with a numeric return value

```text
JSON.GET doc '$.people[?(score(@.age) >= 50)]'
```

Returns people with `age >= 5`.

### Pass multiple arguments (including arrays / strings)

```text
JSON.GET doc '$.rows[?(has_tag(@.tags, "b") == true)]'
```

`@.tags` is serialized as a JSON array string in `ARGV[1]`; the string literal
`"b"` is serialized as `"\"b\""` (a JSON string) in `ARGV[2]`. Prefer
`cjson.decode` on the Lua side when you need structured values.

### Projection (value-returning path)

On `JSON.GET` / `JSON.MGET` / `JSON.RESP` only:

```text
JSON.GET doc 'score($.people[0].age)'
```

Returns `[30]` (nodelist-style array with the computed value).

### Combining with built-ins and logic

```text
JSON.GET doc '$.items[?(is_even(@.n) == true && @.n > 2)]'
JSON.GET doc '$.items[?(length(@.name) > 3 || is_even(@.n) == true)]'
```

Built-in names always take precedence: a user function named `length` is **never**
called; the RFC-style built-in is used instead.

## Supported commands

Any RedisJSON command that evaluates a JSONPath may trigger RO functions when
the path contains a non-built-in function call — including read commands
(`JSON.GET`, `JSON.TYPE`, …) and write commands that locate nodes via a path
(`JSON.SET`, `JSON.DEL`, `JSON.ARRAPPEND`, …).

In all cases the function itself is invoked with **`FCALL_RO`**, so it cannot
perform writes. Attempting a write inside the function fails the call and
aborts the JSON command.

## Limitations and caveats

| Topic | Detail |
| --- | --- |
| **Read-only only** | Functions are always called via `FCALL_RO`. Register them with `flags={'no-writes'}`. Use plain `FCALL` from the client if you need writes; that path is **not** available from JSONPath. |
| **No keys in `KEYS`** | `numkeys` is `0`. Pass any needed key names as string arguments and read them with `redis.call('GET', …)` / `JSON.GET` inside the function (still read-only). |
| **Argument encoding** | Arguments are JSON text in `ARGV`. Decode with `cjson.decode` (Lua) or equivalent. Scalars are JSON tokens (`42`, `true`, `"hi"`); containers are JSON arrays/objects. |
| **Return values** | Prefer JSON-compatible replies: integers, doubles, booleans, null, bulk strings (optionally JSON-encoded), or arrays/maps. Exotic RESP types may be ignored (`Nothing`). |
| **Performance** | Each matching candidate node can invoke the function once (or more, if the function appears multiple times in the expression). Prefer selective paths and cheap functions; consider RediSearch indexes for large corpora. |
| **Errors abort the command** | A failed `FCALL_RO` does **not** silently skip the element; the whole JSON command returns an error. Design functions to avoid unexpected failures on normal data. |
| **Name collisions** | Built-in function names (`length`, `count`, `value`, `match`, `search`, `sum`, `min`, `max`, `avg`, `stddev`, `keys`, `append`, `first`, `last`, `index`, `ceiling`, `floor`, `abs`, `concat`) are reserved. |
| **No caller in unit tests / standalone `jsonpath` binary** | Without an installed caller, unknown functions evaluate to Nothing (same as before this feature). |
| **Nesting / recursion** | A function may call `JSON.GET` with another path that uses RO functions. Respect Redis function / module recursion limits; avoid cycles. |
| **Cluster** | Functions must be loaded on every node that may evaluate the path. Key access inside the function is subject to the usual cluster slot rules. |
| **ACL** | The command's user must be allowed to run `FCALL_RO` / the function. ACL categories for Functions apply as usual. |

## Error examples

Missing function:

```text
JSON.GET doc '$.items[?(no_such_fn(@.n) == true)]'
# ERR FCALL_RO no_such_fn: ...
```

Write attempt inside the function (under `FCALL_RO`):

```text
# ERR FCALL_RO my_fn: ... Read-only ...
```

## Design notes for function authors

1. **Keep functions pure and fast** — they may run once per candidate element.
2. **Validate `ARGV`** and return a clear `redis.error_reply` on bad input so
   operators see actionable errors.
3. **Return booleans** for predicates used as `fn(...) == true`, or numbers for
   numeric comparisons.
4. **Decode JSON arguments** when you pass arrays/objects from the path.
5. Prefer **idempotent reads** of other keys; do not rely on side effects.

## See also

- [`FCALL_RO`](https://redis.io/docs/latest/commands/fcall_ro/)
- [Redis Functions](https://redis.io/docs/latest/develop/interact/programmability/functions/)
- [JSONPath in Redis](https://redis.io/docs/latest/develop/data-types/json/path/)
