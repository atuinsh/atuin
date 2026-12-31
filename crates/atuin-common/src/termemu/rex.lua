-- Run a command in a floating layer over this terminal's window, and wait for the layer to close.
--
-- Arguments: `session`, the ID of the caller's session, if any; `command`, a list; `env`, a table;
-- `cwd`, if any; and `width` and `height`, each either a percentage such as "80%" or a number of
-- cells such as "100".

local TERMINAL = "com.superlogical.terminal"

local function check(value, err)
  if value == nil then error(err, 0) end
  return value
end

-- The width and height of this terminal, as shares of its layer.
local function share_of_layer(node)
  if node.split then
    local width, height = share_of_layer(node.split.before)
    if width then return width, height end
    return share_of_layer(node.split.after)
  end
  if node.block_id == rex.block_id then return node.rect[3], node.rect[4] end
end

-- The window that holds this terminal, and the terminal's width and height as shares of it.
local function find_window()
  for _, window in ipairs(check(rex.session.view()).windows) do
    for _, layer in ipairs(window.layers) do
      local width, height = share_of_layer(layer.layout)
      if width then
        return window.window_id, width * layer.bounds[3], height * layer.bounds[4]
      end
    end
  end
  error("this terminal is not in a window", 0)
end

-- `length` as a share of the window, given that `cells` cells take up `share` of the window.
local function to_share(length, cells, share)
  local percent = length:match("^(.+)%%$")
  if percent then return tonumber(percent) / 100 end
  return math.min(1, tonumber(length) * share / cells)
end

-- A terminal that was started from this one, such as another terminal emulator's, inherits this
-- one's variables. The process that Rex started in this terminal leads the terminal's session.
local process = check(rex.block.call(TERMINAL, "process", { block_id = rex.block_id }))
local leader = process.child and process.child.pid
if rex.args.session and rex.args.session ~= leader then
  error("the caller runs in another terminal", 0)
end

local window_id, width_share, height_share = find_window()
local size = check(rex.block.call(TERMINAL, "size", { block_id = rex.block_id }))
local width = to_share(rex.args.width, size.columns, width_share)
local height = to_share(rex.args.height, size.rows, height_share)

local layer = check(rex.session.new_layer{
  window_id = window_id,
  bounds = { (1 - width) / 2, (1 - height) / 2, width, height },
  focus = true,
  layout = rex.layout.block{
    flavor = TERMINAL .. ".shell",
    options = {
      command = rex.args.command,
      shell = "none",
      env = rex.args.env,
      cwd = rex.args.cwd,
    },
  },
})
rex.wait("block_closed", { block_id = layer.block_ids[1] })
-- Rex focuses a neighbor of this terminal when the layer closes.
rex.session.focus_block{ block_id = rex.block_id }
