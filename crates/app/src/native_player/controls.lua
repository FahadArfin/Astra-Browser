-- Draw and hit-test in the same logical coordinates, including in fullscreen.
local assdraw = require 'mp.assdraw'
local options = {live=false}
require('mp.options').read_options(options,'astra')
local osd = mp.create_osd_overlay('ass-events')
local get = mp.get_property_number
local white, red, black = 'FFFFFF','4230FF','0A0807'
local buttons, held, menu, sleep, last, last_hover = {},nil,nil,nil,nil,false
local sleep_end=0
local scale, width, height = 1,0,0
local function clock(t)
    t=math.max(0,math.floor(t))
    if t>=3600 then return string.format('%d:%02d:%02d',t/3600,t/60%60,t%60) end
    return string.format('%d:%02d',t/60,t%60)
end
local function pointer()
    local x,y=mp.get_mouse_pos()
    return x/scale,y/scale
end
local function clamp(x) return math.min(1,math.max(0,x)) end
local function can_seek()
    return not options.live and mp.get_property_bool('seekable')
end
local function timer(minutes)
    if sleep then sleep:kill(); sleep=nil end
    if minutes>0 then
        sleep_end=mp.get_time()+minutes*60
        sleep=mp.add_timeout(minutes*60,function()
            sleep=nil
            mp.set_property_bool('pause',true)
        end)
    end
end
local heights, fps, serial = {}, -1, 0
local wanted, tile_key, tile_path, shown, request_timer
local function thumbnail(key,px,py)
    if key~=wanted then
        wanted=key
        if request_timer then request_timer:kill() end
        if key then
            request_timer=mp.add_timeout(.09,function()
                serial=serial+1
                mp.set_property_native('user-data/astra-preview',{key=key,serial=serial})
            end)
        end
    end
    if key and tile_key==key and tile_path then
        local ox,oy=math.floor(px*scale-144),math.floor(py*scale-162)
        local id=tile_path..':'..ox..':'..oy
        if shown~=id then
            mp.commandv('overlay-add',37,ox,oy,tile_path,0,'bgra',288,162,1152)
            shown=id
        end
    elseif shown then
        mp.commandv('overlay-remove',37)
        shown=nil
    end
    if not key and tile_path then
        tile_key,tile_path=nil,nil
        mp.set_property_native('user-data/astra-preview',{clear=true})
    end
end
local activity=mp.get_time()+1
local fade_timer
-- Interpolate from the current opacity, even on a mid-animation reversal.
-- Run the frame timer only during the transition. No idle animation loop.
local fade_from,fade_to,fade_start,fade_duration=0,0,0,1
local function opacity_transition(now,hide)
    local t=clamp((now-fade_start)/fade_duration)
    local alpha=fade_from+(fade_to-fade_from)*t*t*(3-2*t)
    local target=hide and 1 or 0
    if target~=fade_to then
        fade_from,fade_to,fade_start=alpha,target,now
        fade_duration=(hide and .42 or .17)*math.max(.35,math.sqrt(math.abs(target-alpha)))
    end
    if fade_timer then
        if alpha==target then fade_timer:kill() else fade_timer:resume() end
    end
    return alpha
end
local function draw()
    local w,h=mp.get_osd_size()
    if not w or w<2 or h<2 then return end
    scale=math.min(w/330,h/325,math.max(1,h/870))
    width,height=w/scale,h/scale
    local x,y=pointer()
    local bar,row=height-67,height-34
    local paused=mp.get_property_bool('pause')
    local now=mp.get_time()
    local on_bar=y>=bar-16 and y<=height and x>=0 and x<=width
    local hide=not (held or menu or paused or on_bar) and now-activity>=.8
    local fade=opacity_transition(now,hide)
    if hide and fade>=1 then
        thumbnail(nil)
        if last then osd:remove();last=nil end
        buttons={}
        return
    end
    local a=assdraw.ass_new()
    local function paint(color,alpha)
        a:new_event()
        a:append(string.format('{\\an7\\pos(0,0)\\bord0\\shad0\\1c&H%s&\\1a&H%02X&}',color or white,alpha or 0))
        a:draw_start()
    end
    local function rect(l,t,r,b,radius,color,alpha)
        if r<=l or b<=t then return end
        paint(color,alpha)
        a:round_rect_cw(l,t,r,b,math.min(radius,(r-l)/2,(b-t)/2))
        a:draw_stop()
    end
    local function dot(cx,cy,r,c) rect(cx-r,cy-r,cx+r,cy+r,r,c) end
    local function label(cx,cy,text,size,color,align)
        a:new_event()
        a:append(string.format('{\\an%d\\pos(%.1f,%.1f)\\fnSegoe UI Semibold\\fs%d\\bord0\\shad0\\1c&H%s&}%s',align or 5,cx,cy,size,color or white,text))
    end
    local function pill(l,r) rect(l,row-22,r,row+22,22,black,88) end
    buttons={}
    local tip
    local function hit(l,t,r,b,name,fn,kind)
        table.insert(buttons,{l=l,t=t,r=r,b=b,fn=fn,kind=kind})
        if x>=l and x<r and y>=t and y<b then
            if name then tip={name,(l+r)/2} end
            return true
        end
    end
    local function button(cx,name,fn)
        if hit(cx-22,row-23,cx+22,row+23,name,fn) then
            rect(cx-21,row-21,cx+21,row+21,21,white,212)
        end
    end
    for i=0,29 do
        rect(0,height-120+i*4,width,height-116+i*4,0,black,255-i*3)
    end
    local dur,pos=get('duration',0),get('time-pos',0)
    local vod=dur>0 and can_seek()
    local function fraction(px) return clamp((px-16)/(width-32)) end
    local dragging=held and held.kind=='seek'
    local hover=vod and hit(5,bar-13,width-5,bar+10,nil,function(px)
        mp.commandv('seek',fraction(px)*dur,'absolute+exact')
    end,'seek')
    local progress=vod and clamp(pos/dur) or 1
    if dragging then progress=fraction(x) end
    local endx=16+(width-32)*progress
    local thick=(hover or dragging) and 3.5 or 2.3
    rect(16,bar-thick,width-16,bar+thick,thick,white,175)
    if vod then
        local buffered=clamp((pos+get('demuxer-cache-duration',0))/dur)
        rect(16,bar-thick,16+(width-32)*buffered,bar+thick,thick,white,145)
    end
    rect(16,bar-thick,endx,bar+thick,thick,red)
    if vod then dot(endx,bar,(hover or dragging) and 8 or 6,red) end
    local live_hover=options.live and ((y>=bar-14 and y<=bar+10) or (x>=(width>=530 and 202 or 118) and x<=(width>=530 and 292 or 208) and math.abs(y-row)<21))
    if (hover or dragging or live_hover) and not menu then
        local margin=math.max(65,149/scale)
        local px=math.min(width-margin,math.max(margin,x))
        local key=fps>=0 and math.floor(math.min(math.max(0,dur-.1),fraction(x)*dur)*fps) or nil
        if not live_hover then
            local marker=16+fraction(x)*(width-32)
            rect(marker-1,bar-18,marker+1,bar+5,1,white,20)
            dot(marker,bar,6,white)
            dot(marker,bar,3,black)
        end
        thumbnail(w>=300 and h>=310 and key or nil,px,bar-72)
        rect(px-57,bar-63,px+57,bar-21,21,black,16)
        label(px,bar-42,live_hover and 'LIVE' or clock(fraction(x)*dur),24)
    else
        thumbnail(nil)
    end

    local function toggle() mp.commandv('cycle','pause') end
    pill(14,58)
    button(36,paused and 'Play   K' or 'Pause   K',toggle)
    if paused then
        paint();a:move_to(30,row-10);a:line_to(46,row);a:line_to(30,row+10);a:draw_stop()
    else
        for _,i in ipairs({28,38}) do rect(i,row-9,i+6,row+9,2,white) end
    end
    local vx=88
    local muted=mp.get_property_bool('mute')
    local vol=get('volume',0)
    local slider=width>=530
    pill(vx-22,vx+(slider and 106 or 22))
    button(vx,muted and 'Unmute   M' or 'Mute   M',function() mp.commandv('cycle','mute') end)
    paint();a:move_to(vx-11,row-4);a:line_to(vx-6,row-4);a:line_to(vx,row-10)
    a:line_to(vx,row+10);a:line_to(vx-6,row+4);a:line_to(vx-11,row+4);a:draw_stop()
    if muted or vol==0 then label(vx+8,row,'×',18)
    else
        for i=1,(vol>45 and 2 or 1) do
            local dx,dy=3*i,4*i
            paint();a:move_to(vx+dx,row-dy)
            a:bezier_curve(vx+dx+dy*.75,row-dy*.5,vx+dx+dy*.75,row+dy*.5,vx+dx,row+dy)
            a:line_to(vx+dx+1.5,row+dy+1)
            a:bezier_curve(vx+dx+dy*.75+2,row+dy*.5,vx+dx+dy*.75+2,row-dy*.5,vx+dx+1.5,row-dy-1)
            a:draw_stop()
        end
    end
    local left=vx+(slider and 114 or 30)
    if slider then
        local l=vx+24
        hit(l-2,row-21,l+80,row+21,string.format('%d%%',vol),function(px)
            mp.set_property_number('volume',clamp((px-l)/66)*100)
            mp.set_property_bool('mute',false)
        end,'volume')
        local v=l+66*(muted and 0 or clamp(vol/100))
        rect(l,row-2,l+66,row+2,2,white,170)
        rect(l,row-2,v,row+2,2,white)
        dot(v,row,6,white)
    end
    if vod then
        local time=clock(pos)..' / '..clock(dur)
        if width<420 then time=clock(pos) end
        local size=math.min(width-144-left,math.max(76,#time*8+25))
        pill(left,left+size)
        label(left+size/2,row,time,math.min(17,math.floor(size*1.9/#time)))
    else
        pill(left,left+90)
        dot(left+21,row,5,red)
        label(left+54,row,'LIVE',16)
    end

    local fx=width-37
    local cc=false
    for _,track in ipairs(mp.get_property_native('track-list') or {}) do
        if track.type=='sub' and width>580 then cc=true;break end
    end
    local fit=width>=470
    local gx=fx-(fit and 100 or 50)
    pill(gx-(cc and 74 or 24),fx+24)
    if cc then
        button(gx-50,'Captions',function() mp.commandv('cycle','sub') end)
        label(gx-50,row,'CC',18)
        if mp.get_property('sid')~='no' then rect(gx-61,row+12,gx-39,row+15,1,red) end
    end
    button(gx,'Settings',function() menu=not menu and 'main' or nil end)
    label(gx,row,'⚙',29)
    local quality=get('height',0)
    if quality>=720 then
        rect(gx+4,row-17,gx+23,row-5,3,red)
        label(gx+13,row-11,quality>=2160 and '4K' or 'HD',10)
    end
    if fit then
        button(fx-50,'Fit or fill',function() mp.set_property_number('panscan',get('panscan',0)>0 and 0 or 1) end)
        local mx=fx-50
        for _,d in ipairs({-1,1}) do
            rect(mx-11,row+8*d-1,mx+11,row+8*d+1,1,white)
            rect(mx+10*d-1,row-8,mx+10*d+1,row+8,1,white)
        end
        label(mx,row-1,'‹ ›',16)
    end
    button(fx,'Fullscreen   F',function() mp.commandv('cycle','fullscreen') end)
    for _,d in ipairs({-1,1}) do for _,j in ipairs({-1,1}) do
        local cx,cy=fx+d*9,row+j*8
        rect(cx-1,cy-3*j-3,cx+1,cy-3*j+3,0,white)
        rect(cx-3*d-3,cy-1,cx-3*d+3,cy+1,0,white)
    end end
    if menu then
        local items={}
        local function add(name,value,fn) table.insert(items,{name,value,fn}) end
        if menu=='main' then
            if vod then
                add('Playback speed',string.format('%g×   ›',get('speed',1)),function() menu='speed' end)
            end
            add('Sleep timer',sleep and math.ceil((sleep_end-mp.get_time())/60)..' min' or 'Off   ›',function() menu='sleep' end)
            add('Video fit',get('panscan',0)>0 and 'Fill' or 'Fit',function()
                mp.set_property_number('panscan',get('panscan',0)>0 and 0 or 1)
            end)
            if #heights>0 then
                add('Quality',string.format('%dp  %d fps   ›',quality,math.floor(get('container-fps',0)+.5)),function() menu='quality' end)
            else
                add('Resolution',string.format('%dp  %d fps',quality,math.floor(get('container-fps',0)+.5)))
            end
        elseif menu=='quality' then
            add('‹   Quality','',function() menu='main' end)
            for _,v in ipairs(heights) do
                local suffix=v>=2160 and '  4K' or (v>=720 and '  HD' or '')
                add(v..'p'..suffix,v==quality and '✓' or '',function()
                    menu=nil
                    if v~=quality then
                        serial=serial+1
                        mp.set_property_native('user-data/astra-quality',{height=v,position=vod and get('time-pos',0) or 0,serial=serial})
                        mp.osd_message('Switching to '..v..'p…',1)
                    end
                end)
            end
        else
            local speed=menu=='speed'
            add(speed and '‹   Playback speed' or '‹   Sleep timer','',function() menu='main' end)
            for _,v in ipairs(speed and {.5,.75,1,1.25,1.5,2} or {0,15,30,45,60}) do
                local name=speed and (v==1 and 'Normal' or v..'×') or (v==0 and 'Off' or v..' minutes')
                add(name,speed and get('speed',1)==v and '✓' or '',function()
                    if speed then mp.set_property_number('speed',v) else timer(v) end
                    menu=nil
                end)
            end
        end
        local rh=math.min(44,(height-108)/#items)
        local l,r=width-294,width-14
        local top=bar-23-rh*#items
        rect(l,top-7,r,bar-16,16,black,30)
        for i,it in ipairs(items) do
            local cy=top+(i-.5)*rh
            if it[3] and hit(l+6,cy-rh/2,r-6,cy+rh/2,nil,it[3],'menu') then
                rect(l+6,cy-rh/2,r-6,cy+rh/2,9,white,215)
            end
            label(l+19,cy,it[1],17,white,4)
            label(r-19,cy,it[2],16,'E3E3E3',6)
        end
    elseif tip and not dragging then
        local half=#tip[1]*4+14
        local cx=math.max(half+6,math.min(width-half-6,tip[2]))
        rect(cx-half,bar-48,cx+half,bar-15,10,black,42)
        label(cx,bar-32,tip[1],16)
    end
    if fade>0 then
        local alpha=math.floor(255*fade)
        a.text=a.text:gsub('\\1a&H(%x%x)&',function(hex)
            return string.format('\\1a&H%02X&',math.floor(alpha+(1-fade)*tonumber(hex,16)))
        end):gsub('\\fnSegoe',string.format('\\1a&H%02X&\\fnSegoe',alpha))
    end
    if last~=a.text or width~=osd.res_x or height~=osd.res_y then
        last=a.text
        osd.res_x,osd.res_y,osd.data=width,height,last
        osd:update()
    end
end
fade_timer=mp.add_periodic_timer(1/60,draw)
fade_timer:kill()
mp.add_forced_key_binding('MBTN_LEFT','astra-click',function(e)
    activity=mp.get_time()
    if not last then draw() end
    local x,y=pointer()
    if e.event=='down' or e.event=='press' then
        held=nil
        for i=#buttons,1,-1 do
            local b=buttons[i]
            if x>=b.l and x<b.r and y>=b.t and y<b.b then held=b;break end
        end
        if menu and (not held or held.kind~='menu') then
            menu,held=nil,nil
        elseif not held and y<height-80 then
            held={fn=function() mp.commandv('cycle','pause') end}
        elseif held and held.kind=='volume' then held.fn(x) end
    end
    if e.event=='up' or e.event=='press' then
        if held and not e.canceled then held.fn(x) end
        held=nil
    end
    draw()
end,{complex=true})
mp.add_forced_key_binding('mouse_move','astra-hover',function()
    activity=mp.get_time()
    if held and held.kind=='volume' then held.fn(pointer()) end
    local _,y=pointer()
    if fade_to==1 or not last or menu or y>height-85 or held or last_hover then draw() end
    last_hover=y>height-85
end)
mp.add_forced_key_binding('MBTN_LEFT_DBL','astra-full',function()
    local _,y=pointer()
    if y<height-80 and not menu then mp.commandv('cycle','fullscreen') end
end)
-- Coalesce wheel ticks and hold repeats into one short volume ramp.
local volume_target, volume_timer
volume_timer=mp.add_periodic_timer(1/60,function()
    local current=get('volume',0)
    local delta=volume_target-current
    if math.abs(delta)<.13 then
        mp.set_property_number('volume',volume_target)
        volume_timer:kill()
        volume_target=nil
    else
        mp.set_property_number('volume',current+delta*.37)
    end
    draw()
end)
volume_timer:kill()
mp.register_script_message('astra-volume',function(amount,origin)
    local from_tab=origin=='tab'
    if from_tab and (mp.get_property_bool('mute',true) or mp.get_property_bool('core-idle',true)) then return end
    activity=mp.get_time()
    local current=volume_target or get('volume',0)
    local floor=from_tab and math.min(current,1) or 0
    volume_target=math.max(floor,math.min(100,current+tonumber(amount)))
    if not from_tab then mp.set_property_bool('mute',false) end
    volume_timer:resume()
    draw()
end)
mp.register_script_message('astra-seek',function(amount)
    if not can_seek() then return end
    activity=mp.get_time()
    mp.commandv('seek',tonumber(amount),'relative+exact')
    draw()
end)
mp.register_script_message('astra-catalog',function(list,rate)
    heights={}
    for h in list:gmatch('%d+') do heights[#heights+1]=tonumber(h) end
    fps=tonumber(rate) or -1
    draw()
end)
mp.register_script_message('astra-tile',function(key,path)
    if tonumber(key)==wanted then
        tile_key,tile_path=wanted,path
        draw()
    end
end)

mp.observe_property('osd-dimensions','native',draw)
mp.observe_property('pause','bool',function() activity=mp.get_time();draw() end)
mp.add_periodic_timer(0.25,draw)
