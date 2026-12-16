// Four samples from a single streaming CDF. The random numbers are
// conditional coordinates within the surviving interval, not four
// unrelated reservoirs. The weights below include the sample count.
struct LightSampleSet {
    uint4 id;
    float4 mass, coordinate;
    float total;
};
LightSampleSet stratifiedLights(float phase) {
    LightSampleSet s=(LightSampleSet)0;
    s.coordinate=(float4(0,1,2,3)+phase)*0.25;
    return s;
}
void considerLight(inout LightSampleSet s,uint id,float mass) {
    if(mass<=0)return;
    float next=s.total+mass;
    float boundary=s.total/next;
    bool4 replace=s.coordinate>=boundary;
    float4 lower=s.coordinate/max(boundary,1e-20);
    float4 upper=(s.coordinate-boundary)/max(1.0-boundary,1e-20);
    s.coordinate=clamp(select(replace,upper,lower),0,asfloat(0x3f7fffffu));
    s.id=select(replace,id.xxxx,s.id);
    s.mass=select(replace,mass.xxxx,s.mass);
    s.total=next;
}

struct LightProposal {
    LightSampleSet tail;
    uint4 exact;
    uint count, strongest;
    float peak,peakMass,energy;
};
LightProposal initProposal(float phase) {
    LightProposal p=(LightProposal)0;
    p.tail=stratifiedLights(phase);
    return p;
}

void offerLight(inout LightProposal p,uint id,float strength,float guide) {
    if(strength<=0)return;
    if(p.count<4)p.exact[p.count]=id;
    ++p.count;
    float mass=strength*guide;
    p.energy+=strength;
    // Defer the largest unoccluded candidate. A newly revealed key
    // light cannot be starved by visibility observed before the move.
    if(strength>p.peak) {
        p.peak=strength;
        considerLight(p.tail,p.strongest,p.peakMass);
        p.strongest=id;
        p.peakMass=mass;
    }else considerLight(p.tail,id,mass);
}
struct SelectedLights {
    uint4 id;
    float4 weight;
};
SelectedLights finishLights(LightProposal p,float discardPhase) {
    SelectedLights result;
    if(p.count<=4) {
        result.id=p.exact;
        result.weight=select(uint4(0,1,2,3)<p.count,1.0,0.0);
    } else if(4*p.peak>p.energy) {
        // The removed stratum must be uniform and independent of its CDF
        // coordinate. The other three each have inclusion probability 3/4.
        uint slot=min(3u,uint(discardPhase*4.0));
        result.id=p.tail.id;
        result.weight=p.tail.total/(3.0*p.tail.mass);
        result.id[slot]=p.strongest;
        result.weight[slot]=1;
    } else {
        considerLight(p.tail,p.strongest,p.peakMass);
        result.id=p.tail.id;
        result.weight=p.tail.total/(4.0*p.tail.mass);
    }
    return result;
}
