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

	if ya.pdf_preview then
		if ya.pdf_zoom(Url(file.url), step) then
			ya.emit("peek", { force = true, only_if = file.url })
		end
		return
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
	if not cache then
		return
	end
	local scale = math.min(1440, math.max(rt.preview.max_width, rt.preview.max_height))
	local quality = rt.preview.image_quality
	return Url(cache .. string.format(".pdf-lite-%d-q%d.jpg", scale, quality)), scale, "quality=" .. quality
end

local function publish_jpeg(cache, jpeg)
	local tmp, create_err = fs.unique("file", Url(cache .. ".tmp"))
	if not tmp then
		return false, create_err
	end

	local ok, err = fs.write(tmp, jpeg)
	if ok then
		ok, err = fs.rename(tmp, cache)
	end
	if not ok then
		fs.remove("file", tmp)
	end
	return ok, err
end

local function render_page(job, cache, scale, jpegopt, crop)
	if fs.cha(cache) then
		return true
	end

	-- Read Poppler's JPEG from stdout before publishing it to the shared cache.
	-- stylua: ignore
	local output, err = Command("pdftoppm")
		:env("LC_ALL", "C")
		:arg({
			"-f", job.skip + 1,
			"-l", job.skip + 1,
			"-singlefile",
			"-scale-to", scale,
			"-jpeg", "-jpegopt", jpegopt,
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

	return publish_jpeg(cache, output.stdout)
end

local function resize_view(cache, info, factor, width, height)
	local crop_w = math.min(info.w, math.max(1, math.floor(width / factor + 0.5)))
	local crop_h = math.min(info.h, math.max(1, math.floor(height / factor + 0.5)))
	local left = math.floor((info.w - crop_w) / 2)
	local top = math.floor((info.h - crop_h) / 2)
	local filter = string.format("crop=%d:%d:%d:%d:exact=1,scale=%d:%d:flags=bicubic",
		crop_w, crop_h, left, top, width, height)

	-- stylua: ignore
	local output = Command("ffmpeg"):arg({
		"-nostdin", "-loglevel", "error",
		"-threads", "1", "-i", tostring(cache),
		"-filter_threads", "1", "-vf", filter,
		"-frames:v", "1", "-threads", "1",
		"-c:v", "mjpeg", "-q:v", "3", "-f", "image2pipe", "pipe:1",
	}):output()
	if output and output.status.success and #output.stdout > 0 then
		return output.stdout
	end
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
	local view = Url(cache .. string.format(".zoom-raster-%d-%dx%d.jpg", scale, view_w, view_h))
	if fs.cha(view) then
		return view
	end

	local ok, render_err
	local jpeg = resize_view(cache, info, factor, view_w, view_h)
	if jpeg then
		ok, render_err = publish_jpeg(view, jpeg)
	else
		local left = math.floor((width - view_w) / 2)
		local top = math.floor((height - view_h) / 2)
		local crop = { "-x", left, "-y", top, "-W", view_w, "-H", view_h }
		ok, render_err = render_page(job, view, scale, "quality=" .. rt.preview.image_quality, crop)
	end
	if ok and not render_err then
		return view
	end
	return nil, render_err
end

function M:peek(job)
	if ya.pdf_preview then
		local key = ya.file_cache(job)
		if not key then
			return
		end
		local bound, err = ya.pdf_preview(job.file.url, key, job.skip, job.area)
		if bound then
			return ya.emit("peek", { bound - 1, only_if = job.file.url, upper_bound = true })
		end
		return ya.preview_widget(job, err)
	end

	local cache, scale, jpegopt = preview_cache(job)
	if not cache then
		return
	end

	local ok, err, bound = render_page(job, cache, scale, jpegopt)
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
	if ya.pdf_preload then
		local key = ya.file_cache(job)
		if key then
			return ya.pdf_preload(job.file.url, key, job.area)
		end
		return true
	end
	if ya.pdf_preview then
		return true
	end
	local cache, scale, jpegopt = preview_cache(job)
	if not cache then
		return true
	end

	return render_page(job, cache, scale, jpegopt)
end

return M
