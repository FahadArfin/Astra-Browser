-- Astra's in-video controls use mpv's existing OSD and decoder clock.
local assdraw = require 'mp.assdraw'
local osd = mp.create_osd_overlay('ass-events')
local get = mp.get_property_number
local white, red, black = 'FFFFFF', '4542FF', '0C0909'
local buttons, drag, last = {}, nil, nil
local scale, width, height = 1, 0, 0
local function clock(t)
    t = math.max(0, math.floor(t))
    if t >= 3600 then return string.format('%d:%02d:%02d', t/3600, t/60%60, t%60) end
    return string.format('%d:%02d', t/60, t%60)
end
local function pointer()
    local x,y = mp.get_mouse_pos()
    return x/scale,y/scale
end
local function clamp(x) return math.min(1,math.max(0,x)) end
local function draw()
    local w,h = mp.get_osd_size()
    if not w or w < 2 or h < 2 then return end
    scale = math.min(w/310, h/125, math.max(1, h/835))
    width,height = w/scale,h/scale
    local x,y = pointer()
    local bar, row = height-53,height-26
    local a = assdraw.ass_new()
    local function paint(color,alpha)
        a:new_event()
        a:append(string.format('{\\an7\\pos(0,0)\\bord0\\shad0\\1c&H%s&\\1a&H%02X&}',color,alpha or 0))
        a:draw_start()
    end
    local function rect(x1,y1,x2,y2,r,color,alpha)
        if x2<=x1 then return end
        paint(color,alpha)
        a:round_rect_cw(x1,y1,x2,y2,math.min(r,(x2-x1)/2))
        a:draw_stop()
    end
    local function label(cx,cy,text,size,color)
        a:new_event()
        a:append(string.format('{\\an5\\pos(%.1f,%.1f)\\fnSegoe UI Semibold\\fs%d\\bord0\\shad0\\1c&H%s&}%s',cx,cy,size,color or white,text))
    end
    buttons = {}
    local tip
    local function hit(left,top,right,bottom,name,fn)
        table.insert(buttons,{left,top,right,bottom,fn})
        if x>=left and x<right and y>=top and y<bottom then
            tip={name,(left+right)/2}
            return true
        end
    end
    local function button(cx,name,fn)
        if hit(cx-21,row-20,cx+21,row+20,name,fn) then
            rect(cx-19,row-19,cx+19,row+19,19,white,206)
        end
    end
    for i=0,23 do
        rect(0,bar-47+i*2,width,bar-45+i*2,0,black,255-i*7)
    end
    rect(0,bar+1,width,height,0,black,84)
    local dur = get('duration',0)
    local pos = get('time-pos',0)
    local vod = dur>0 and mp.get_property('media-title')~='Twitch' and mp.get_property_bool('seekable')
    local right = width-16
    local function fraction(px) return clamp((px-16)/(right-16)) end
    local hover = vod and hit(10,bar-12,right+6,bar+7,'seek',function(px,release)
        if release then mp.commandv('seek',fraction(px)*dur,'absolute+exact') end
    end)
    local endx = vod and 16+(right-16)*clamp(pos/dur) or right
    if hover or drag=='seek' then
        local px = math.min(right-24,math.max(40,x))
        rect(px-34,bar-45,px+34,bar-16,9,black,12)
        label(px,bar-31,clock(fraction(x)*dur),16)
        if drag=='seek' then endx=16+(right-16)*fraction(x) end
    end
    local thickness = hover and 3 or 2
    rect(16,bar-thickness,right,bar+thickness,thickness,white,165)
    rect(16,bar-thickness,endx,bar+thickness,thickness,red)
    if vod then rect(endx-6,bar-6,endx+6,bar+6,6,red) end
    local paused=mp.get_property_bool('pause')
    button(33,paused and 'Play' or 'Pause',function() mp.commandv('cycle','pause') end)
    if paused then
        paint(white);a:move_to(27,row-9);a:line_to(42,row);a:line_to(27,row+9);a:draw_stop()
    else
        for _,i in ipairs({26,35}) do rect(i,row-8,i+5,row+8,1,white) end
    end
    local vx=77
    if vod and width>=560 then
        button(78,'Back 10 seconds',function() mp.commandv('seek',-10,'relative') end)
        label(78,row,'−10',17)
        button(123,'Forward 10 seconds',function() mp.commandv('seek',10,'relative') end)
        label(123,row,'+10',17)
        vx=168
    end
    local muted = mp.get_property_bool('mute')
    local vol=get('volume',0)
    button(vx,muted and 'Unmute' or 'Mute',function() mp.commandv('cycle','mute') end)
    paint(white);a:move_to(vx-10,row-4);a:line_to(vx-6,row-4);a:line_to(vx,row-9)
    a:line_to(vx,row+9);a:line_to(vx-6,row+4);a:line_to(vx-10,row+4);a:draw_stop()
    label(vx+7,row,muted and '×' or '))',15)
    local tx=vx+86
    if width>=440 then
        local left=vx+23
        hit(left-3,row-16,left+85,row+16,'Volume',function(px)
            mp.set_property_number('volume',clamp((px-left)/82)*100)
            mp.set_property_bool('mute',false)
        end)
        local v=left+82*(muted and 0 or clamp(vol/100))
        rect(left,row-2,left+82,row+2,2,white,170)
        rect(left,row-2,v,row+2,2,white)
        rect(v-5,row-5,v+5,row+5,5,white)
        tx=tx+93
    end
    if vod then
        label(tx,row,clock(pos)..' / '..clock(dur),16)
    else
        rect(tx-43,row-5,tx-33,row+5,5,red)
        label(tx-8,row,'LIVE',16)
    end
    if vod and width>=520 then
        button(width-85,'Playback speed',function()
            local speed=get('speed',1)
            mp.set_property_number('speed',speed>=2 and 0.5 or speed+0.25)
        end)
        label(width-85,row,string.format('%g×',get('speed',1)),16)
    end
    local fx=width-34
    button(fx,'Fullscreen',function() mp.commandv('cycle','fullscreen') end)
    for _,i in ipairs({-1,1}) do for _,j in ipairs({-1,1}) do
        local cx,cy=fx+i*9,row+j*8
        rect(cx-1,cy-3*j-3,cx+1,cy-3*j+3,0,white)
        rect(cx-3*i-3,cy-1,cx-3*i+3,cy+1,0,white)
    end end
    if tip and tip[1]~='seek' then
        local half=#tip[1]*4+12
        local cx=math.max(half+6,math.min(width-half-6,tip[2]))
        rect(cx-half,bar-45,cx+half,bar-16,8,black,12)
        label(cx,bar-31,tip[1],15)
    end
    if last~=a.text or width~=osd.res_x or height~=osd.res_y then
        last=a.text
        osd.res_x,osd.res_y,osd.data=width,height,last
        osd:update()
    end
end
local action, last_hover
mp.add_forced_key_binding('MBTN_LEFT','astra-click',function(e)
    local x,y=pointer()
    if e.event=='down' or e.event=='press' then
        action,drag=nil,nil
        for _,b in ipairs(buttons) do
            if x>=b[1] and x<b[3] and y>=b[2] and y<b[4] then
                action=b[5]
                if y<height-46 then drag='seek' elseif b[3]-b[1]>60 then drag='volume' end
                break
            end
        end
        if not action and y<height-65 then action=function() mp.commandv('cycle','pause') end end
    end
    if e.event=='up' or e.event=='press' then
        if action and not e.canceled then action(x,true) end
        drag,action=nil,nil
    end
    draw()
end,{complex=true})
mp.add_forced_key_binding('mouse_move','astra-hover',function()
    if drag=='volume' and action then action(pointer()) end
    local _,y=pointer()
    if y>height-75 or drag or last_hover then draw() end
    last_hover=y>height-75
end)
mp.add_forced_key_binding('MBTN_LEFT_DBL','astra-full',function()
    local _,y=pointer()
    if y<height-65 then mp.commandv('cycle','fullscreen') end
end)
mp.observe_property('osd-dimensions','native',draw)
mp.observe_property('pause','bool',draw)
mp.add_periodic_timer(0.25,draw)
