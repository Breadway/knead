-- weather-widget: the temperature outside, in the bar.
--
-- To use it, set your position below and copy this file to
-- ~/.config/bread/modules/. It asks open-meteo.com twice an hour, which sees
-- your address and the position. No account is needed.

local LATITUDE, LONGITUDE = nil, nil -- for example -31.95, 115.86
local EVERY_MS = 30 * 60 * 1000

local M = bread.module({ name = "weather-widget", version = "1.0.0" })

local SKIES = {
    { 0, "sun", "Clear" }, { 2, "cloud", "Partly cloudy" }, { 3, "cloud", "Cloudy" },
    { 48, "cloud", "Fog" }, { 57, "cloud", "Drizzle" }, { 67, "cloud", "Rain" },
    { 77, "cloud", "Snow" }, { 82, "cloud", "Showers" }, { 86, "cloud", "Snow showers" },
    { 99, "bolt", "Thunderstorm" },
}

local function sky(code)
    for _, s in ipairs(SKIES) do
        if code <= s[1] then
            return s[2], s[3]
        end
    end
    return "cloud", "Unknown"
end

local function hide()
    bread.widget.update("weather", { visible = false })
end

local FILE = (os.getenv("XDG_RUNTIME_DIR") or "/tmp") .. "/bread-weather.json"

local function show()
    local body = bread.fs.read(FILE)
    local all = body and bread.json.decode(body)
    local now = type(all) == "table" and all.current
    if not now or not now.temperature_2m then
        return hide()
    end
    local icon, words = sky(now.weather_code or 3)
    bread.widget.update("weather", {
        visible = true,
        tooltip = words,
        root = { type = "box", on_click = "refresh", children = {
            { type = "icon", name = icon },
            { type = "label", text = string.format("%.0f°", now.temperature_2m) },
        } },
    })
end

-- Fetched on the side, because waiting here would hold up every module.
local function update()
    local url = string.format(
        "https://api.open-meteo.com/v1/forecast?latitude=%.2f&longitude=%.2f&current=temperature_2m,weather_code",
        LATITUDE, LONGITUDE)
    bread.exec(string.format("curl -fsS --max-time 8 -o '%s' '%s' || rm -f '%s'", FILE, url, FILE))
    bread.after(9000, show)
end

function M.on_load()
    if not LATITUDE or not LONGITUDE then
        return
    end
    bread.widget.register({
        id = "weather", placement = "left_of_stats", visible = false,
        root = { type = "label", text = "" },
    })
    bread.on("bread.bar.widget_clicked", function(event)
        if event.data.widget_id == "weather-widget.weather" then
            update()
        end
    end)
    bread.on("bread.network.connected", update)
    bread.after(1000, update)
    bread.every(EVERY_MS, update)
end

return M
