// Geographic relief only. Water boundaries and seismic products have their own geometry.
struct Vertex {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) params: vec2<f32>,
}

@vertex
fn vs(@location(0) pos: vec2<f32>, @location(1) uv: vec2<f32>, @location(2) params: vec2<f32>) -> Vertex {
    return Vertex(vec4<f32>(pos, 0., 1.), uv, params);
}

@group(0) @binding(0) var relief: texture_2d<f32>;
@group(0) @binding(1) var linear_sampler: sampler;
struct Weights { values: array<vec4<f32>, 65> }
@group(1) @binding(0) var<uniform> weights: Weights;

fn pixel(p: vec2<i32>) -> vec4<f32> {
    return textureLoad(relief,clamp(p,vec2<i32>(0),vec2<i32>(textureDimensions(relief))-1),0);
}

fn catmull_axis(f: f32) -> vec3<f32> {
    let w0 = -.5*f*(1.-f)*(1.-f);
    let w1 = 1.-2.5*f*f+1.5*f*f*f;
    let w3 = -.5*f*f*(1.-f);
    return vec3<f32>(w0,w1,w3);
}

// Combine the two positive middle coefficients using hardware interpolation.
fn cubic(pos: vec2<f32>, dim: vec2<f32>) -> vec4<f32> {
    let i = floor(pos);
    let f = pos-i;
    let x = catmull_axis(f.x);
    let y = catmull_axis(f.y);
    let wx = vec3<f32>(x.x,1.-x.x-x.z,x.z);
    let wy = vec3<f32>(y.x,1.-y.x-y.z,y.z);
    let sx = (i.x+.5+vec3<f32>(-1.,1.-x.y/wx.y,2.))/dim.x;
    let sy = (i.y+.5+vec3<f32>(-1.,1.-y.y/wy.y,2.))/dim.y;
    var colour = vec4<f32>(0.);
    for(var j=0u;j<3u;j++) {
        for(var k=0u;k<3u;k++) {
            colour+=textureSampleLevel(relief,linear_sampler,vec2<f32>(sx[k],sy[j]),0.)*wx[k]*wy[j];
        }
    }
    return colour;
}

fn lookup(i:u32)->f32 {return weights.values[i/4u][i%4u];}

// North-up geographic sheets and the display camera have aligned axes. The
// source-space ellipse is determined by both screen derivatives, including DPI.
fn ewa(pos: vec2<f32>, footprint: vec2<f32>) -> vec4<f32> {
    let radius=2.2331306;
    let axes=max(footprint,vec2<f32>(1.))*radius;
    let extent=vec2<i32>(ceil(axes));
    let base=vec2<i32>(floor(pos));
    let frac=fract(pos);
    var sum=vec4<f32>(0.);
    var mass=0.;
    for(var y=1-extent.y;y<=extent.y;y++) {
        for(var x=1-extent.x;x<=extent.x;x++) {
            let offset=vec2<i32>(x,y);
            let delta=(vec2<f32>(offset)-frac)/axes;
            let r2=dot(delta,delta);
            if r2<1. {
                let z=r2*256.;
                let bin=min(u32(z),255u);
                let weight=mix(lookup(bin),lookup(bin+1u),fract(z));
                sum+=weight*pixel(base+offset);
                mass+=weight;
            }
        }
    }
    return sum/mass;
}

fn filtered(in:Vertex)->vec4<f32> {
    let dim=vec2<f32>(textureDimensions(relief));
    let pos=in.uv*dim-.5;
    let dx=dpdx(pos);
    let dy=dpdy(pos);
    let footprint=sqrt(dx*dx+dy*dy);
    if in.params.y<.5 || max(footprint.x,footprint.y)>1.5 {
        return textureSampleLevel(relief,linear_sampler,in.uv,0.)*in.params.x;
    }
    if in.params.y>2.5 {
        return pixel(vec2<i32>(floor(pos+.5)))*in.params.x;
    }
    var value:vec4<f32>;
    if in.params.y<1.5 {value=cubic(pos,dim);} else {value=ewa(pos,footprint);}
    // Keep negative lobes within the source neighbourhood's colour/alpha range.
    let a=vec2<i32>(floor(pos));
    let p00=pixel(a); let p10=pixel(a+vec2<i32>(1,0));
    let p01=pixel(a+vec2<i32>(0,1)); let p11=pixel(a+vec2<i32>(1,1));
    return clamp(value,min(min(p00,p10),min(p01,p11)),max(max(p00,p10),max(p01,p11)))*in.params.x;
}

@fragment fn fs_gamma(in:Vertex)->@location(0) vec4<f32> {return filtered(in);}
@fragment fn fs_srgb(in:Vertex)->@location(0) vec4<f32> {
    let c=filtered(in);
    let rgb=select(pow((c.rgb+.055)/1.055,vec3<f32>(2.4)),c.rgb/12.92,c.rgb<=vec3<f32>(.04045));
    return vec4<f32>(rgb,c.a);
}
