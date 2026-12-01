--- @sync entry

local M = {}

local zoom_levels = { 50, 67, 80, 100, 125, 150, 200, 250, 300 }
local fit_level = 4

local get_zoom = ya.sync(function(state, url)
	return zoom_levels[state.zoom_url == url and state.zoom_level or fit_level]
end)

function M:entry(job)
	local file = cx.active.current.hovered
	local step = math.tointeger(job.args[1])
	if not file or not step then
		return
	end

	if file:mime() ~= "application/pdf" then
		return ya.emit("plugin", { "zoom", tostring(step) })
	end

	local level = self.zoom_url == file.url and self.zoom_level or fit_level
	local next_level = ya.clamp(1, level + step, #zoom_levels)
	if next_level ~= level then
		self.zoom_url, self.zoom_level = Url(file.url), next_level
		ya.emit("peek", { force = true, only_if = file.url })
	end
end

local function preview_cache(job)
	local cache = ya.file_cache(job)
	local scale = math.min(1440, math.max(1, rt.preview.max_width, rt.preview.max_height))
	if cache then
		return Url(cache .. string.format(".pdf-lite-%d-q%d.jpg", scale, rt.preview.image_quality)), scale
	end
end

local function render_page(job, cache, scale, crop)
	if fs.cha(cache) then
		return true
	end

	-- Read Poppler's JPEG from stdout and publish it atomically for peek and preload.
	-- stylua: ignore
	local output, err = Command("pdftoppm")
		:env("LC_ALL", "C")
		:arg({
			"-f", job.skip + 1,
			"-l", job.skip + 1,
			"-singlefile",
			"-scale-to", scale,
			"-jpeg", "-jpegopt", "quality=" .. rt.preview.image_quality,
		})
		:arg(crop or {})
		:arg(tostring(job.file.path))
		:output()

	if not output then
		return true, Err("Failed to start `pdftoppm`, error: %s", err)
	elseif not output.status.success or #output.stdout == 0 then
		local pages = job.skip > 0 and tonumber(output.stderr:match("the last page %((%d+)%)"))
		return true, Err("Failed to convert PDF to image, stderr: %s", output.stderr), pages
	end

	local tmp, create_err = fs.unique("file", Url(cache .. ".tmp"))
	if not tmp then
		return false, create_err
	end

	local ok, write_err = fs.write(tmp, output.stdout)
	if ok then
		ok, write_err = fs.rename(tmp, cache)
	end
	if not ok then
		fs.remove("file", tmp)
	end
	return ok, write_err
end

local function zoom_view(job, cache, zoom)
	local info, err = ya.image_info(cache)
	if not info then
		return nil, err
	end

	local cw, ch = rt.term.cell_size()
	local max_w, max_h = rt.preview.max_width, rt.preview.max_height
	if cw and ch then
		max_w = math.min(max_w, math.floor(job.area.w * cw))
		max_h = math.min(max_h, math.floor(job.area.h * ch))
	end

	local fit = math.min(1, max_w / info.w, max_h / info.h)
	local factor = fit * zoom / 100
	local width = math.max(1, math.floor(info.w * factor + 0.5))
	local height = math.max(1, math.floor(info.h * factor + 0.5))
	local view_w = math.max(1, math.min(width, max_w))
	local view_h = math.max(1, math.min(height, max_h))
	local scale = math.max(width, height)
	local view = Url(cache .. string.format(".zoom-%d-%dx%d.jpg", scale, view_w, view_h))
	local left = math.floor((width - view_w) / 2)
	local top = math.floor((height - view_h) / 2)
	local crop = { "-x", left, "-y", top, "-W", view_w, "-H", view_h }
	local ok, render_err = render_page(job, view, scale, crop)
	if ok and not render_err then
		return view
	end
	return nil, render_err
end

function M:peek(job)
	local cache, scale = preview_cache(job)
	if not cache then
		return
	end

	local ok, err, bound = render_page(job, cache, scale)
	if bound and bound > 0 then
		return ya.emit("peek", { bound - 1, only_if = job.file.url, upper_bound = true })
	elseif not ok or err then
		return ya.preview_widget(job, err)
	end

	local zoom = get_zoom(Url(job.file.url))
	if zoom ~= 100 then
		cache, err = zoom_view(job, cache, zoom)
		if not cache then
			return ya.preview_widget(job, err)
		end
	end

	local _, show_err = ya.image_show(cache, job.area)
	ya.preview_widget(job, show_err)
end

function M:seek(job)
	local h = cx.active.current.hovered
	if h and h.url == job.file.url then
		local step = ya.clamp(-1, job.units, 1)
		ya.emit("peek", { math.max(0, cx.active.preview.skip + step), only_if = job.file.url })
	end
end

function M:preload(job)
	local cache, scale = preview_cache(job)
	if not cache then
		return true
	end

	return render_page(job, cache, scale)
end

return M
