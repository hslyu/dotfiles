--- @sync entry

-- Image zoom adapted from yazi-rs/plugins at 4dc7f1b.
--[[
MIT License

Copyright (c) 2023 yazi-rs

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
]]

local M = {}

local zoom_levels = { 50, 67, 80, 100, 125, 150, 200, 250, 300 }
local fit_level = 4

local get_zoom = ya.sync(function(state, url)
	return zoom_levels[state.zoom_url == url and state.zoom_level or fit_level]
end)

local function preview_size(area)
	local width, height = rt.preview.max_width, rt.preview.max_height
	local cw, ch = rt.term.cell_size()
	if cw and ch then
		width = math.min(width, math.floor(area.w * cw))
		height = math.min(height, math.floor(area.h * ch))
	end
	return width, height
end

local image_view = ya.sync(function(state)
	local file = cx.active.current.hovered
	if not file then
		return
	end
	if state.image_url ~= file.url then
		state.image_url, state.image_level = Url(file.url), 0
	end
	return { url = file.url, level = state.image_level }
end)

local function zoom_error(err)
	ya.notify { title = "Zoom", content = tostring(err), timeout = 5, level = "error" }
end

local save_image_level = ya.sync(function(state, url, old, new)
	local file = cx.active.current.hovered
	if file and file.url == url and state.image_url == url and state.image_level == old then
		state.image_level = new
		return true
	end
end)

local function zoom_image(step)
	local view = image_view()
	if not view then
		return
	end
	local level = ya.clamp(-10, view.level + step, 10)
	if level == view.level then
		return
	end

	local info, info_err = ya.image_info(view.url)
	if not info then
		return zoom_error(Err("Failed to get image info: %s", info_err))
	end

	local area = ui.area("preview")
	local max_w, max_h = preview_size(area)
	local min_w, min_h = math.min(max_w, info.w), math.min(max_h, info.h)
	local w = min_w + math.floor(min_w * level * 0.1)
	local h = min_h + math.floor(min_h * level * 0.1)
	if w > max_w or h > max_h then
		return save_image_level(view.url, view.level, level)
	end

	local tmp = os.tmpname()
	-- stylua: ignore
	local output, err = Command("magick"):arg({
		tostring(view.url.path), "-auto-orient", "-strip",
		"-sample", string.format("%dx%d", w, h),
		"-quality", rt.preview.image_quality, "WEBP:" .. tmp,
	}):output()

	if not output then
		zoom_error(Err("Failed to start `magick`, error: %s", err))
	elseif not output.status.success then
		zoom_error(Err("`magick` exited with error code %s: %s", output.status.code, output.stderr))
	elseif save_image_level(view.url, view.level, level) then
		ya.image_show(Url(tmp), area)
	end
end

function M:entry(job)
	local action = job.args[1]
	if action == "reload" then
		return ya.emit("peek", { force = true })
	elseif action == "image" then
		return zoom_image(tonumber(job.args[2]) or 0)
	end

	local file = cx.active.current.hovered
	local step = math.tointeger(action)
	if not file or not step then
		return
	end

	if file:mime() ~= "application/pdf" then
		return ya.emit("plugin", { "preview-tools", "image " .. tostring(step), mode = "async" })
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

local function preview_cache(key)
	local scale = math.min(1440, math.max(rt.preview.max_width, rt.preview.max_height))
	local quality = rt.preview.image_quality
	return Url(key .. string.format(".pdf-lite-%d-q%d.jpg", scale, quality)), scale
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

local function render_page(job, cache, scale, crop)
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

	local max_w, max_h = preview_size(job.area)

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
		ok, render_err = render_page(job, view, scale, crop)
	end
	if ok and not render_err then
		return view
	end
	return nil, render_err
end

function M:peek(job)
	local key = ya.file_cache(job)
	if not key then
		return
	end

	if ya.pdf_preview then
		local bound, err = ya.pdf_preview(job.file.url, key, job.skip, job.area)
		if bound then
			return ya.emit("peek", { bound - 1, only_if = job.file.url, upper_bound = true })
		end
		return ya.preview_widget(job, err)
	end

	local cache, scale = preview_cache(key)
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
	local key = ya.file_cache(job)
	if not key then
		return true
	end

	if ya.pdf_preload then
		return ya.pdf_preload(job.file.url, key, job.area)
	elseif ya.pdf_preview then
		return true
	end

	local cache, scale = preview_cache(key)
	return render_page(job, cache, scale)
end

return M
