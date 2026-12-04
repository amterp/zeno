local util = {}

function util.over(used, limit)
  return used ~= nil and used >= limit
end

function util.nudge_key(pane_id)
  return "nudge:" .. pane_id
end

return util
