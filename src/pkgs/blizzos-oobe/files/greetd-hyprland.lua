hl.config({
  misc = {
    disable_hyprland_logo = true,
    disable_splash_rendering = true,
    background_color = "rgb(0e1014)",
  },
})

hl.on("hyprland.start", function()
  hl.exec_cmd("/usr/lib/blizzos/regreet-session")
end)
