#ifndef IRRADIANCE_WEIGHTS_INCLUDED
#define IRRADIANCE_WEIGHTS_INCLUDED
// Distances are in cell units, so a change of clipmap does not change
// the Chebyshev test. Half precision can put E[d]^2 slightly above E[d²].
float fieldVisibility(float2 moments,float distance) {
    if(distance<=moments.x)return 1;
    float variance=abs(moments.y-moments.x*moments.x);
    float gap=distance-moments.x;
    float visibility=variance/max(variance+gap*gap,1.e-12);
    return max(0.05,visibility*visibility*visibility);
}
float fieldWeight(float cosine,float visibility,float validity) {
    float wrapped=saturate(cosine*0.5+0.5);
    float w=(wrapped*wrapped+0.2)*visibility;
    float attenuate=saturate(w/0.2);
    return max(0.0001,w*attenuate*attenuate*max(validity,0.001));
}
bool fieldValid(uint backCount,uint directions,float nearestFront) {
    return backCount*10u<directions && nearestFront>0.01;
}
float fieldKernel(float radiusSq) {
    float angle=sqrt((12.566370614/float(FIELD_RES*FIELD_RES))*radiusSq);
    return pow(saturate(cos(angle)),64.0);
}
#endif
