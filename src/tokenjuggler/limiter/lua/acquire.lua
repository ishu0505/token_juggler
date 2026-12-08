-- Atomic route selection, hierarchical budgets and reservation pools.
-- Buckets: {tat-key, ms/unit, units, burst-ms, rate-key}.
local spec = cjson.decode(ARGV[1])
local t = redis.call('TIME')
local now = tonumber(t[1]) * 1000 + math.floor(tonumber(t[2]) / 1000)
if spec.vk and spec.vk > 0 then
  local current = tonumber(redis.call('HGET', KEYS[spec.vk], 'version') or '0')
  if current ~= spec.v then return cjson.encode({ok=0, stale=true}) end
end
if spec.done and spec.done > 0 and redis.call('EXISTS', KEYS[spec.done]) == 1 then
  return cjson.encode({ok=0, wait=-1, why={'aborted'}})
end

local function fit(buckets)
  local tats, score = {}, 0
  for j, b in ipairs(buckets) do
    local tat = tonumber(redis.call('GET', KEYS[b[1]]) or '0')
    local old_rate = tonumber(redis.call('GET', KEYS[b[5]]) or b[2])
    -- Carry outstanding units across a rate change; never reset usage.
    tat = now + math.max(0, tat - now) / old_rate * b[2]
    local ttl = math.ceil(math.max(b[4], tat - now)) + 1000
    redis.call('SET', KEYS[b[5]], tostring(b[2]), 'PX', ttl)
    if tat > now then
      redis.call('SET', KEYS[b[1]], string.format('%.3f', tat), 'PX', ttl)
    end
    local cost = b[3] * b[2]
    if cost > b[4] then return nil, j, -1 end
    local next_tat = tat + cost
    if next_tat - now > b[4] then return nil, j, next_tat - now - b[4] end
    tats[j] = next_tat
    score = math.max(score, (next_tat - now) / b[4])
  end
  return tats, score
end

local function available(check)
  local key = KEYS[check[1]]
  redis.call('ZREMRANGEBYSCORE', key, '-inf', now)
  return redis.call('ZCARD', key) < check[2]
end

local function evaluate(c)
  if c.cool and c.cool > 0 then
    local ttl = redis.call('PTTL', KEYS[c.cool])
    if ttl > 0 then return nil, 'cooldown', ttl end
  end
  local tats, a, b = fit(c.b)
  if not tats then return nil, (b < 0 and 'too_large:' or 'full:') .. a, b end
  local plan = {tats=tats, src=0, qp={}, qt={}, cp={}}
  local score = a
  if c.sr == 1 and (not c.s or #c.s == 0) then return nil, 'reserved', -1 end
  if c.s and #c.s > 0 then
    local wait, why = -1, nil
    for i, group in ipairs(c.s) do
      local gt, ga, gb = fit(group)
      if gt then plan.src=i; plan.st=gt; score=math.max(score,ga); break end
      if not why then why=i .. ':' .. ga end
      if gb >= 0 and (wait < 0 or gb < wait) then wait=gb end
    end
    if plan.src == 0 then return nil, 'no_source:' .. why, wait end
  end
  for pi, pool in ipairs(c.qp or {}) do
    local selected, wait = 0, -1
    for i, bucket in ipairs(pool) do
      local bt, ba, bw = fit({bucket})
      if bt then selected=i; plan.qt[pi]=bt; break end
      if bw >= 0 and (wait < 0 or bw < wait) then wait=bw end
    end
    if selected == 0 then return nil, 'task_reserved', wait end
    plan.qp[pi]=selected
  end
  if c.conc and not available(c.conc) then return nil, 'busy', 50 end
  for _, check in ipairs(c.cc or {}) do
    if not available(check) then return nil, 'busy', 50 end
  end
  for pi, pool in ipairs(c.cp or {}) do
    local selected = 0
    for i, check in ipairs(pool) do
      if available(check) then selected=i; break end
    end
    if selected == 0 then return nil, 'task_reserved', (#pool > 0 and 50 or -1) end
    plan.cp[pi]=selected
  end
  return plan, score
end

local function write(buckets, tats)
  for j, b in ipairs(buckets) do
    local ttl = math.ceil(tats[j] - now) + 1000
    redis.call('SET', KEYS[b[1]], string.format('%.3f', tats[j]), 'PX', ttl)
    redis.call('SET', KEYS[b[5]], tostring(b[2]), 'PX', ttl)
  end
end
local function lease(check)
  redis.call('ZADD', KEYS[check[1]], now + spec.l, spec.m)
  redis.call('PEXPIRE', KEYS[check[1]], spec.l + 60000)
end
local function commit(c, plan, index)
  write(c.b, plan.tats)
  if plan.src > 0 then write(c.s[plan.src], plan.st) end
  for pi, i in ipairs(plan.qp) do write({c.qp[pi][i]}, plan.qt[pi]) end
  if c.conc then lease(c.conc) end
  for _, check in ipairs(c.cc or {}) do lease(check) end
  for pi, i in ipairs(plan.cp) do lease(c.cp[pi][i]) end
  return cjson.encode({ok=index, src=plan.src, qp=plan.qp, cp=plan.cp})
end

local order, why = {}, {}
local n = #spec.c
for i=1,n do order[i]=i; why[i]='' end
if spec.rr and spec.rr > 0 and n > 1 then
  local offset = redis.call('INCR', KEYS[spec.rr])
  redis.call('PEXPIRE', KEYS[spec.rr], 86400000)
  for i=1,n do order[i]=((i-1+(offset-1)%n)%n)+1 end
end
local best, best_plan, best_score, wait = 0, nil, nil, -1
for _, ci in ipairs(order) do
  local plan, a, b = evaluate(spec.c[ci])
  if plan then
    if spec.mode ~= 'least' then return commit(spec.c[ci],plan,ci) end
    if not best_score or a < best_score then best=ci; best_plan=plan; best_score=a end
  else
    why[ci]=a
    if b >= 0 and (wait < 0 or b < wait) then wait=b end
  end
end
if best > 0 then return commit(spec.c[best],best_plan,best) end
return cjson.encode({ok=0,wait=wait,why=why})
