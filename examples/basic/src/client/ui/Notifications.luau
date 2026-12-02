--!strict
local RoGrid = require("@rogrid")

local Notifications = {}

Notifications.show = RoGrid.event(function(message: string)
	print(`[Notification] {message}`)
end)

Notifications.toast = RoGrid.unreliable(function(title: string, priority: "low" | "high")
	print(`[Toast:{priority}] {title}`)
end)

return Notifications
