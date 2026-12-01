local M = {}

local function preview_cache(job)
	local cache = ya.file_cache(job)
	local scale = math.min(1440, math.max(1, rt.preview.max_width, rt.preview.max_height))
	if cache then
		return Url(cache .. string.format(".pdf-lite-%d-q%d.jpg", scale, rt.preview.image_quality)), scale
	end
end

local function render_page(job, cache, scale)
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
			tostring(job.file.path),
		})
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
