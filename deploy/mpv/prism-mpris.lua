-- prism-mpris: lets Prism show this mpv as a media player (MPRIS) for media keys, the media
-- widget and the phone. Written by prismd while Settings > System > mpv Media Controls is on and
-- mpv-mpris is not installed; prismd removes it again otherwise. Edits are overwritten.
--
-- It only opens mpv's JSON IPC on a socket of its own in $XDG_RUNTIME_DIR/prism-mpv/, named
-- after mpv's pid; prismd's mpv bridge talks to mpv through it. When you set
-- input-ipc-server yourself, that socket is used instead (its path goes into <pid>.ipc).

local utils = require("mp.utils")

local runtime = os.getenv("XDG_RUNTIME_DIR")
if runtime == nil or runtime == "" then
    return
end
local dir = runtime .. "/prism-mpv"
local info = utils.file_info(dir)
if info == nil or not info.is_dir then
    return -- prismd is not running its mpv bridge
end

local pid = mp.get_property_number("pid") or utils.getpid()
local own = mp.get_property("input-ipc-server", "")
local file
if own ~= "" then
    file = dir .. "/" .. pid .. ".ipc"
    local f = io.open(file, "w")
    if f == nil then
        return
    end
    f:write(own)
    f:close()
else
    file = dir .. "/" .. pid .. ".sock"
    mp.set_property("input-ipc-server", file)
end

-- mpv leaves its socket file behind when it quits.
mp.register_event("shutdown", function()
    os.remove(file)
end)
