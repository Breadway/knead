-- The parts of the bread API that are easier to write in Lua.
local bread = ...

print = function(...)
    local parts = table.pack(...)
    for i = 1, parts.n do parts[i] = tostring(parts[i]) end
    bread.log(table.concat(parts, "\t"))
end

-- Nothing here may start a program or stop Knead behind its back.
os = { time = os.time, date = os.date, clock = os.clock, difftime = os.difftime, getenv = os.getenv }

-- Lua switches the time limit off inside error handlers and finalizers, so
-- handlers run after the error instead, and finalizers are refused.
local pcall, rawget, setmetatable_ = pcall, rawget, setmetatable

function xpcall(fn, handler, ...)
    local result = table.pack(pcall(fn, ...))
    if result[1] then return table.unpack(result, 1, result.n) end
    return false, handler(result[2])
end

function setmetatable(t, meta)
    if type(meta) == "table" and rawget(meta, "__gc") ~= nil then
        error("__gc is not available in Knead", 2)
    end
    return setmetatable_(t, meta)
end

local function resume(co, ...)
    local ok, err = coroutine.resume(co, ...)
    if not ok then error(err, 0) end
end

function bread.spawn(fn)
    resume(coroutine.create(fn))
end

function bread.wait(pattern, opts)
    local co, main = coroutine.running()
    if main then error("bread.wait only works inside bread.spawn", 2) end
    local timer
    local waiting = bread.once(pattern, function(event)
        if timer then bread.cancel(timer) end
        resume(co, event)
    end)
    if opts and opts.timeout then
        timer = bread.after(opts.timeout, function()
            bread.off(waiting)
            resume(co, nil)
        end)
    end
    return coroutine.yield()
end

function bread.debounce(delay, fn)
    local timer
    return function(...)
        local args = table.pack(...)
        if timer then bread.cancel(timer) end
        timer = bread.after(delay, function()
            timer = nil
            fn(table.unpack(args, 1, args.n))
        end)
    end
end
