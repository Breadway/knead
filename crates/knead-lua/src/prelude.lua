-- What is different from other Lua, to keep a script from holding Knead up.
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
