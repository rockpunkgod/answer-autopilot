//! Re-read an isolated correction next to a struck answer on a cloze table.
//! Work in row-local coordinates. No page-wide change to ink thresholds.
use super::*;
use crate::{grade_page::Source,ink};
use image::Luma;

const CHECKED:u32=1;

fn open(item:&Value)->bool{
    if truthy(&item["original_review"])||!choice_item(item)||!matches!(text(&item["mark"]),""|"未批改"|"错") {return false}
    if truthy(&item["cloze_margin_verified"]){
        return !super::verified_elsewhere(item) && item["mark"]=="错"
            && item["correction"]==item["cloze_margin_read"]["correction"]
            && item["student"]==item["cloze_margin_read"]["student"];
    }
    !verified(item)&&!letter(&item["correction"])
}

fn eligible(v:&Value)->bool{
    if v["cloze_margin_checked"]==CHECKED||truthy(&v["original_review"])||v["status"]!="GRADED" {return false}
    let mut sections=rows(&v["materials"]).iter().filter(|m|kind(m)==Some(Kind::Cloze));
    sections.next().is_some_and(|m|rows(&m["items"]).iter().any(open))&&sections.next().is_none()
}

fn band(line:layout::Line,lines:&[layout::Line],w:i32,h:i32)->Option<BoxRect>{
    let rect=line.rect;
    let middle=|r:BoxRect|(r[1]+r[3])/2;
    let y=middle(rect);
    let height=rect[3]-rect[1];
    if height<14||height>h/2{return None;}
    let mut left=Vec::new();
    let mut steps=Vec::new();
    for other in lines{
        if other.kind!=Kind::Cloze{continue}
        let distance=other.number-line.number;
        if distance==0 && rect!=other.rect{return None;}
        if distance==0 || distance.abs()>3{continue;}
        let step=(middle(other.rect)-y)/distance;
        if (height*2/3..=height*2).contains(&step)&&(other.rect[0]-rect[0]).abs()<=height*2{
            steps.push(step);
            left.push(other.rect[0]);
        }
    }
    if steps.len()<2{return None}
    steps.sort_unstable();
    left.sort_unstable();
    let pitch=steps[steps.len()/2];
    let x=left[left.len()/2];
    let start=(x-3*pitch).max(0);
    let end=(x+pitch*5/4).min(rect[2]).min(w);
    let top=(y-pitch/2).max(0);
    let bottom=(y+(pitch+1)/2).min(h);
    (end-start>=pitch&&bottom-top>=pitch*4/5).then_some([start,top,end,bottom])
}

struct Masks {
    red:GrayImage,
    dark:GrayImage,
    ink:GrayImage,
    strokes:GrayImage,
}

fn masks(page:&RgbImage,[x,y,r,b]:BoxRect)->Masks{
    let (w,h)=((r-x)as u32,(b-y)as u32);
    let mut gray=Vec::with_capacity((w*h)as usize);
    let mut delta=Vec::with_capacity((w*h)as usize);
    for yy in y..b{
        for xx in x..r{
            let p=page.get_pixel(xx as u32,yy as u32);
            gray.push(ink::grayscale(p));
            delta.push(p[0].saturating_sub(p[1].max(p[2])));
        }
    }
    let quantile=|v:&[u8],pct:usize|{
        let mut values=v.to_vec();
        *values.select_nth_unstable((v.len()-1)*pct/100).1
    };
    let white=u16::from(quantile(&gray,80));
    let base=quantile(&delta,50);
    let red=base.saturating_add((white/14).max(10)as u8);
    let faint=base.saturating_add((white/26).max(3)as u8);
    let layer=|pred:&dyn Fn(u16,u8)->bool|GrayImage::from_fn(w,h,|xx,yy|{
        let i=(yy*w+xx)as usize;
        Luma([u8::from(pred(u16::from(gray[i]),delta[i]))])
    });
    Masks{
        red:layer(&|_,d|d>=red),
        dark:layer(&|v,d|v*100<white*40&&d<red),
        // Both arms must have local red support. A grey pencil cross or a
        // printed letter cannot verify a correction just because it is dark.
        ink:layer(&|v,d|d>=red || d>=faint&&v*100<white*80),
        strokes:layer(&|v,_|v*100<white*77),
    }
}

fn candidates(m:&Masks)->PhotoResult<Vec<(BoxRect,BoxRect)>>{
    let h=m.red.height()as i32;
    let (_,red)=ink::components(&m.red)?;
    let (_,dark)=ink::components(&m.dark)?;
    let mut pairs=Vec::new();
    for mark in red.iter().skip(1){
        let [l,t,r,b]=mark.bbox;
        let (w,height)=(r-l,b-t);
        if w<6 || height<h*2/5 || height>=h || w>height*5/4
            || (t+b-h).abs()>h/2 || mark.area*8<(w*height)as usize
            || t==0 || b==h {continue;}
        for written in dark.iter().skip(1){
            let [a,u,c,v]=written.bbox;
            if a<r || a-r>h || c-a<h/5 || c-a>h || v-u<h/3
                || (v+u-t-b).abs()>h*2/3 || written.area*12<((v-u)*(c-a))as usize {continue;}
            let strike=[(a-h/5).max(r),0,(c+h/5).min(m.ink.width()as i32),h];
            let both=pixels::tile(&m.ink,strike);
            if let Some([cx,cy])=pixels::crossing(&both,(h*2/3).max(1))?{
                let x=cx+strike[0];
                if (a..c).contains(&x)&&(u..v).contains(&cy){
                    pairs.push((mark.bbox,written.bbox));
                }
            }
        }
    }
    Ok(pairs)
}

// A pointed handwritten D may resemble a triangle to the text recognizer.
// Test the luminance strokes, not the colour halo produced by JPEG compression.
// Require the left stem, descending cap, open centre and converging right side.
fn pointed_d(g:&GrayImage)->bool{
    let (w,h)=(g.width()as i32,g.height()as i32);
    if w<8 || h<14 || w*3<h || w*10>h*9{return false}
    let spans=(0..h).map(|y|{
        let has=|x:&i32|g.get_pixel(*x as u32,y as u32)[0]!=0;
        let l=(0..w).find(has).unwrap_or(w);
        let r=(0..w).rfind(has).unwrap_or(-1);
        let inner=(w/3..w*2/3).filter(has).count()as i32;
        (l,r,inner)
    }).collect::<Vec<_>>();
    let cap=spans.iter().position(|&(_,r,_)|r*5>=4*w);
    if !cap.is_some_and(|i|(h/10..=h/3).contains(&(i as i32))) {return false;}
    let zone=|lo:i32,hi:i32|&spans[(h*lo/100)as usize..(h*hi/100)as usize];
    let left=zone(24,76);
    let top=zone(25,48);
    let foot=zone(75,96);
    left.iter().filter(|&&(l,_,_)|l*3<=w).count()*5>=left.len()*4
        && top.iter().filter(|&&(l,r,inner)|l*3<w && r*3>=2*w && inner*7<w).count()*2>=top.len()
        && foot.iter().filter(|&&(l,r,_)|l<=r && (r-l)*3<w*2 && r*5<=w*4).count()*2>=foot.len()
        && zone(0,15).iter().any(|&(l,r,_)|l*3<=w && r>=l)
        && zone(85,100).iter().any(|&(l,r,_)|l*2<w && r>=l)
}

fn agreed(reads:&[(String,f64)],min:f64)->Option<&str>{
    let [(a,p),(b,q)]=reads else{return None};
    let a=a.trim();
    (p.min(*q)>=min&&a==b.trim()&&matches!(a,"A"|"B"|"C"|"D")).then_some(a)
}

fn resolve(m:&Masks,red:BoxRect,dark:BoxRect,read:&mut impl FnMut(&mut [RgbImage])->PhotoResult<Vec<(String,f64)>>)->PhotoResult<Option<(String,String)>>{
    let rw=red[2]-red[0];
    let crop=[(red[0]-rw/5).max(0),(red[1]-2).max(0),(red[2]+rw/5).min(dark[0]),(red[3]+2).min(m.ink.height()as i32)];
    let mut strokes=pixels::tile(&m.strokes,crop);
    let area=[0,0,strokes.width()as i32,strokes.height()as i32];
    // On a bright sheet a saturated red pen may be lighter than the grey cutoff.
    let mut glyph=pixels::extent(&strokes,area);
    if glyph.is_none_or(|g|g[3]-g[1]<(red[3]-red[1])*2/3){
        strokes=pixels::tile(&m.red,red);
        glyph=Some([0,0,strokes.width()as i32,strokes.height()as i32]);
    }
    let Some(g)=glyph else{return Ok(None)};
    let mut images=Vec::from(review::isolated(&m.dark,dark,[4,12]));
    images.extend(review::isolated(&strokes,g,[4,9]));
    let reads=read(&mut images)?;
    if reads.len()!=4{return Ok(None)}
    let Some(student)=agreed(&reads[..2],0.88)else{return Ok(None)};
    let pointed=pointed_d(&pixels::tile(&strokes,g));
    let correction=agreed(&reads[2..],0.88).or_else(||{
        agreed(&reads[2..],0.4).filter(|&l|l=="D" && pointed)
    });
    Ok(correction.filter(|&c|c!=student).map(|c|(student.to_owned(),c.to_owned())))
}

fn apply(v:&mut Value,page:&RgbImage,readings:&[Row],mut read:impl FnMut(&mut [RgbImage])->PhotoResult<Vec<(String,f64)>>)->PhotoResult<()>{
    let lines=layout::lines(readings);
    if lines.iter().filter(|r|r.kind==Kind::Cloze).count()<3{return Ok(())}
    let mut changes=Vec::new();
    let mut inspected=false;
    for line in lines.iter().filter(|l|l.kind==Kind::Cloze){
        static PREFIX:LazyLock<Regex>=LazyLock::new(||Regex::new(r"^\s*[ABCD×√()\s]*([0-9]{1,3})\s*[.．、)）]").unwrap());
        if readings.iter().any(|(rect,s,_)|*rect==line.rect
            && PREFIX.captures(s).and_then(|c|c[1].parse::<i32>().ok()).is_some_and(|n|n!=line.number)){
            continue;
        }
        let mut rows=items(v).filter(|((m,_),r)|kind(&v["materials"][*m])==Some(Kind::Cloze)
           &&number(r).parse::<i32>().ok()==Some(line.number));
        let Some((pos,item))=rows.next()else{continue};
        if rows.next().is_some() || !open(item){continue}
        let Some(area)=band(*line,&lines,page.width()as i32,page.height()as i32)else{continue};
        inspected=true;
        let m=masks(page,area);
        let pairs=candidates(&m)?;
        if let [(red,dark)]=pairs.as_slice()
            && let Some((student,correction))=resolve(&m,*red,*dark,&mut read)?{
            changes.push((pos,student,correction));
        }
    }
    for ((m,i),student,correction) in changes {
        let item=&mut v["materials"][m]["items"][i];
        item["cloze_margin_read"]=json!({"student":student,"correction":correction});
        item["student"]=student.into();
        remove(item,"correction_unclear");
        remove(item,"original_uncertain");
        item["correction"]=correction.into();
        item["mark"]="错".into();
        item["evidence"]="本行左侧有独立红笔订正，右侧原选被交叉划掉。".into();
        item["cloze_margin_verified"]=true.into();
    }
    if inspected { v["cloze_margin_checked"]=CHECKED.into(); }
    Ok(())
}

pub(crate) fn review_source(ocr:&mut PageOcr,record:&mut Value,source:&Source<'_>)->PhotoResult<bool>{
    if !eligible(record){return Ok(false)}
    let page=source.upright(ocr)?;
    let readings=ocr.rows(page,true,false)?;
    apply(record,page,&readings,|imgs|ocr.isolated_readings(imgs))?;
    Ok(record["cloze_margin_checked"]==CHECKED)
}

#[cfg(test)]
mod tests;
