#include "specular_path.slang"
#include "sampling/phase.slang"

void samplingContracts(uint* test) {
    Reservoir<uint> empty=(Reservoir<uint>)0;
    test[0]=!empty.valid() && empty.normalization()==0;
    empty.initialRIS(7u,1.,0.,0.);
    empty.initialRIS(7u,-1.,1.,0.);
    empty.initialRIS(7u,asfloat(0x7fc00000u),1.,0.);
    test[1]=empty.count==0 && !empty.valid();
    empty.initialRIS(0u,0.,1.,0.);
    test[2]=empty.count==1 && !empty.valid();
    empty.initialRIS(9u,3.,0.25,0.9);
    test[3]=empty.valid() && empty.selected==9u && empty.normalization()==2;

    // Successive target functions are deliberately different. Import W,
    // never the old target. Capping M preserves the estimate for a
    // constant integrand even after many rounds of temporal reuse.
    ReuseBudget budget={4,2};
    Reservoir<float3> state=(Reservoir<float3>)0;
    float3 value=float3(0.2,1,3);
    state.initialRIS(value,0.5,0.25,0.);
    [loop]for(uint frame=0;frame<48;frame++) {
        Reservoir<float3> next=(Reservoir<float3>)0;
        float target=0.25+float(frame%4);
        next.initialRIS(value,target,0.25,0);
        temporalResampling(next,state.selected,exportWeight(state),target,1,budget,0.33);
        state=next;
    }
    test[4]=state.count==5 && all(state.selected==value) && abs(state.normalization()-4)<1.e-5;
    Reservoir<float3> combined=(Reservoir<float3>)0;
    spatialResampling(combined,state.selected,exportWeight(state),2,0.5,budget,0.);
    test[5]=combined.count==2 && abs(combined.normalization()-2)<1.e-5;
    spatialResampling(combined,value,exportWeight(state),1.,0.,budget,0.);
    test[6]=combined.count==2 && combined.sum==8;

    // Two candidates, source density 1/2. The selection law is 1:3
    // while the estimated integrand is 5:7. Its discrete sum is 12.
    float estimate=0;
    uint selected=0;
    [loop]for(uint i=0;i<1024;i++) {
        Reservoir<uint> ris=(Reservoir<uint>)0;
        ris.initialRIS(0u,1.,.5,0.);
        ris.initialRIS(1u,3.,.5,(float(i)+0.5)/1024.);
        selected+=ris.selected;
        estimate+=ris.normalization()*(ris.selected==0?5.:7.);
    }
    test[7]=selected==768 && abs(estimate/1024.-12.)<1.e-3;
    test[8]=balanceMIS(0,0)==0 && balanceMIS(1,3)+balanceMIS(3,1)==1 &&
            abs(mixturePdf(0.25,0.75,0.5)-0.5)<1.e-5;
    float3 axis=float3(0,0,1);
    test[9]=abs(cosinePdf(axis,axis)*3.14159265-1)<1.e-6 && cosinePdf(axis,-axis)==0;
    uint2 mask=0;
    uint grid=0;
    [loop]for(uint j=0;j<16;j++) {
        SampleSequence stream={j,23u};
        uint2 q=uint2(stream.sobol(7)*16.0);
        mask|=1u<<q;
        grid|=1u<<((q.x/4)+4*(q.y/4));
    }
    test[10]=all(mask==65535u) && grid==65535u;
    test[11]=all(stratified4(asfloat(0x3f7fffffu))<1);
    test[12]=withinLifetime(1u,0xffffffffu,2u) && !withinLifetime(1u,0xfffffffeu,2u);
    ProbeUpdate update=probeUpdate(2.,10.,4.,0.5);
    test[13]=update.count()==4 && update.fraction()==0.5;
    SampleBudget cap={2u,7u};
    test[14]=cap.admits(1,42) && cap.admits(2,6) && !cap.admits(2,7) && !cap.admits(3,0);
    test[15]=all(sobolBits(0)==0) && any(sobolBits(256)!=sobolBits(0)) &&
            all(samplePhase(256)==samplePhase(0)) &&
            all(noiseTile(uint2(32,32),64)==uint2(0,0)) &&
            all(noiseTile(uint2(31,31),0xffffffffu)==uint2(255,255));

    // Sparse histories must be self-validating, even after a skipped frame.
    uint lo=encodePhase(float2(0,1));
    test[16]=lo==0xffff0000u && all(decodePhase(lo)>0) && all(decodePhase(lo)<1);
    uint phase=encodePhase(float2(0.75,0.56));
    test[17]=all(abs(decodePhase(phase)-float2(0.75,0.56))<1.0/65536.0);
    PhaseSampler sampler=(PhaseSampler)0;
    sampler.initial(lo,1.,0.);
    sampler.initial(phase,1.,0.);
    PhaseHistory prev=sampler.history(0xffffffffu);
    test[18]=prev.recent(0u) && !prev.recent(1u) && prev.phase==phase;
    test[19]=prev.weight.normalization==1 && prev.weight.count==2;
    PhaseSampler next=(PhaseSampler)0;
    next.initial(lo,3.,0.);
    next.reuse(prev,3.,budget,true,0.);
    PhaseHistory saved=next.history(0);
    test[20]=saved.phase==phase && saved.weight.count==3 && saved.weight.normalization==1;
    prev.phase=42;
    next.reuse(prev,3.,budget,false,0.);
    test[21]=saved.phase==phase && next.state.selected==42 && next.state.normalization()==1;
    test[22]=all(next.counters==uint4(1,1,1,1));
    prev.weight.normalization=asfloat(0x7fc00000u);
    test[23]=!prev.recent(0u);
    prev.weight.normalization=1;
    prev.weight.count=asfloat(0x7f800000u);
    temporalResampling(next.state,0u,prev.weight,3.,1.,budget,0.);
    test[24]=next.state.count==5;
    next.state.initialRIS(0u,2.,1.,1.);
    next.state.offer(0u,0.,1.,1.,0.);
    test[25]=next.state.count==5 && next.state.selected==42;
    float3 d=normalize(float3(-0.1,0.38,-0.92));
    test[26]=dot(d,unpackDirection16(packDirection16(d)))>0.999999;
    test[27]=all(measuredDirection(0,0,0,d)==d);
    Distribution zero={0,0},active={2,8};
    test[28]=zero.inversePdf()==0 && active.pdf()*active.inversePdf()==1;
    // The erased stratum cannot bias its own deterministic contribution.
    LightProposal a=initProposal(0.23);
    [unroll]for(uint i=0;i<5;i++)offerLight(a,i,i==4?10.:1.,1.);
    test[29]=anchorSlot(a,0.)==1 && anchorSlot(a,0.99)==4 &&
        finishLights(a,0.99).id.w==4;

    // One bright anchor (63) and a unit tail light present in half of
    // the candidate sets. Its conditional selection probability is 2/8.
    // Blocking the anchor should still recover unit linear power.
    float2 gridEstimate=0;
    uint visibleCount=0;
    [loop]for(uint trial=0;trial<128;++trial) {
        Reservoir<uint> set=(Reservoir<uint>)0;
        set.includeCandidate(0,logImportance(63.),1.,.5);
        if(trial<64)set.includeCandidate(1,logImportance(1.),2.,(trial+.5)/64.);
        gridEstimate[set.selected]+=set.enumeratedWeight()*(set.selected==0?63.:1.);
        visibleCount+=uint(set.selected==1);
    }
    test[30]=all(abs(gridEstimate/128-float2(63,1))<.001) && visibleCount==16;
    Reservoir<uint> bad=(Reservoir<uint>)0;
    bad.includeCandidate(1,1,.5,0.);
    test[31]=bad.count==0 && bad.enumeratedWeight()==0;
}
