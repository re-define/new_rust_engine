// Unit incident vector points towards the interface. The normal points
// against it. eta is the ratio of incident to transmitted IOR.
struct Interface {
    float3 direction;
    float transmit;
    bool internal;
};

Interface dielectric(float3 incident,float3 n,float eta) {
    Interface b;
    float ci=saturate(-dot(n,incident));
    float k=1-eta*eta*max(0.0,1-ci*ci);
    b.internal=k<=0 && eta>1;
    if(b.internal) {
        b.direction=reflect(incident,n);
        b.transmit=0;
        return b;
    }
    float ct=sqrt(max(0.0,k));
    b.direction=incident*eta+n*(eta*ci-ct);
    float rs=(eta*ci-ct)/max(1e-7,eta*ci+ct);
    float rp=(ci-eta*ct)/max(1e-7,ci+eta*ct);
    b.transmit=saturate(1-0.5*(rs*rs+rp*rp));
    return b;
}

float3 beerLambert(float3 extinction,float distanceM) {
    return exp(-min(80.0,max(0.0,extinction)*max(0.0,distanceM)));
}

// Parallel faces cancel angular deflection, retaining lateral displacement.
// This is also a deterministic fallback for non-watertight geometry.
float3 slabOffset(float3 inside,float3 n,float thickness) {
    return inside*(thickness/max(0.001,-dot(n,inside)));
}
