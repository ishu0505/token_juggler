-- Expiring runtime observations. Records contain IDs and state, never prompts.
local t = redis.call('TIME')
local now = tonumber(t[1])*1000 + math.floor(tonumber(t[2])/1000)
local expired = redis.call('ZRANGEBYSCORE', KEYS[1], '-inf', now)
for _, member in ipairs(expired) do redis.call('HDEL', KEYS[2], member) end
redis.call('ZREMRANGEBYSCORE', KEYS[1], '-inf', now)
if ARGV[1] == 'write' then
  if ARGV[3] == '' then
    redis.call('ZREM', KEYS[1], ARGV[2]); redis.call('HDEL', KEYS[2], ARGV[2])
  else
    redis.call('ZADD', KEYS[1], now + tonumber(ARGV[4]), ARGV[2])
    redis.call('HSET', KEYS[2], ARGV[2], ARGV[3])
    redis.call('PEXPIRE', KEYS[1], tonumber(ARGV[4])*2)
    redis.call('PEXPIRE', KEYS[2], tonumber(ARGV[4])*2)
  end
  return {}
end
return redis.call('HVALS', KEYS[2])
