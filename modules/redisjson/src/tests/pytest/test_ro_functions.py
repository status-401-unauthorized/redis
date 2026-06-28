# -*- coding: utf-8 -*-
"""Integration tests: JSONPath filters calling user functions via FCALL_RO."""

from RLTest import Env
from includes import *


IS_EVEN_LIB = r"""#!lua name=jsonfilterlib
redis.register_function{
  function_name='is_even',
  callback=function(keys, args)
    local n = tonumber(args[1])
    if not n then return redis.error_reply('is_even: not a number') end
    return n % 2 == 0
  end,
  flags={'no-writes'}
}
redis.register_function{
  function_name='score',
  callback=function(keys, args)
    local age = tonumber(args[1])
    if not age then return redis.error_reply('score: not a number') end
    return math.floor(age * 10)
  end,
  flags={'no-writes'}
}
redis.register_function{
  function_name='has_tag',
  callback=function(keys, args)
    local ok, tags = pcall(cjson.decode, args[1])
    if not ok then return false end
    local tag = args[2]
    -- args[2] is JSON-encoded; strip quotes if present
    if tag:sub(1,1) == '"' then
      local ok2, decoded = pcall(cjson.decode, tag)
      if ok2 then tag = decoded end
    end
    for _, t in ipairs(tags) do
      if t == tag then return true end
    end
    return false
  end,
  flags={'no-writes'}
}
-- Intentionally NOT no-writes: must be rejected by FCALL_RO.
redis.register_function('writer', function(keys, args)
  redis.call('SET', 'side_effect', '1')
  return true
end)
"""


def _load_lib(env):
    env.expect('FUNCTION', 'LOAD', 'REPLACE', IS_EVEN_LIB).equal('jsonfilterlib')


def test_filter_is_even(env):
    """JSON.GET filter uses is_even via FCALL_RO."""
    _load_lib(env)
    env.expect('JSON.SET', 'doc', '$',
               '{"items":[{"n":1},{"n":2},{"n":3},{"n":4}]}').equal('OK')
    res = env.cmd('JSON.GET', 'doc', '$.items[?(is_even(@.n) == true)]')
    # STRING format returns a JSON array string
    env.assertEqual(res, '[{"n":2},{"n":4}]')


def test_filter_score_comparison(env):
    _load_lib(env)
    env.expect('JSON.SET', 'doc', '$',
               '{"people":[{"age":3},{"age":5},{"age":7}]}').equal('OK')
    res = env.cmd('JSON.GET', 'doc', '$.people[?(score(@.age) >= 50)]')
    env.assertEqual(res, '[{"age":5},{"age":7}]')


def test_filter_has_tag(env):
    _load_lib(env)
    env.expect('JSON.SET', 'doc', '$',
               '{"rows":[{"tags":["a","b"]},{"tags":["c"]}]}').equal('OK')
    res = env.cmd('JSON.GET', 'doc', '$.rows[?(has_tag(@.tags, "b") == true)]')
    env.assertEqual(res, '[{"tags":["a","b"]}]')


def test_projection_user_function(env):
    _load_lib(env)
    env.expect('JSON.SET', 'doc', '$', '{"n":21}').equal('OK')
    # score doubles as projection when used at the top level
    res = env.cmd('JSON.GET', 'doc', 'score($.n)')
    env.assertEqual(res, '[210]')


def test_builtin_still_works_with_lib_loaded(env):
    _load_lib(env)
    env.expect('JSON.SET', 'doc', '$',
               '{"items":[{"s":"abc"},{"s":"ab"}]}').equal('OK')
    res = env.cmd('JSON.GET', 'doc', '$.items[?(length(@.s) == 3)]')
    env.assertEqual(res, '[{"s":"abc"}]')


def test_missing_function_errors(env):
    env.expect('JSON.SET', 'doc', '$', '{"items":[{"n":1}]}').equal('OK')
    env.expect('JSON.GET', 'doc', '$.items[?(no_such_fn(@.n) == true)]').error().contains('FCALL_RO')


def test_write_function_rejected(env):
    """FCALL_RO must reject functions that write."""
    _load_lib(env)
    env.expect('JSON.SET', 'doc', '$', '{"items":[{"n":1}]}').equal('OK')
    env.expect('JSON.GET', 'doc', '$.items[?(writer(@.n) == true)]').error()
    # side effect key must not have been created
    env.assertEqual(env.cmd('EXISTS', 'side_effect'), 0)


def test_json_type_with_ro_function(env):
    _load_lib(env)
    env.expect('JSON.SET', 'doc', '$',
               '{"items":[{"n":2,"t":"x"},{"n":1,"t":"y"}]}').equal('OK')
    # TYPE on a filtered path — exercises RO functions on a non-GET read command
    res = env.cmd('JSON.TYPE', 'doc', '$.items[?(is_even(@.n) == true)].t')
    # May be a list of types depending on RESP version / module version
    env.assertTrue(res == ['string'] or res == 'string' or 'string' in str(res))
