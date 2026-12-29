// Local C ABI for the public NGX Vulkan helpers. No SDK types appear in
// the renderer, and no driver-owned pointer escapes the owning session.
#define WIN32_LEAN_AND_MEAN
#define NOMINMAX
#include <windows.h>
#include <vulkan/vulkan.h>
#include <nvsdk_ngx_helpers_vk.h>
#include <nvsdk_ngx_helpers_dlssd_vk.h>
#include <nvsdk_ngx_helpers_dlssd_d3d.h> // Portable DLSSD optimal-size helper.
#include <cstddef>
#include <cstdint>
#include <new>

namespace {
// Unique project identifier for this custom engine (not an NVIDIA App ID).
constexpr char project[] = "ba3cf30b-6a94-4c55-a8f0-f7f6e060b51d";
constexpr char version[] = "NewRustEngine 0.1";

struct Session {
    NVSDK_NGX_FeatureCommonInfo common{};
    NVSDK_NGX_FeatureDiscoveryInfo info{};
    const wchar_t* binaries = nullptr;
    VkDevice device = VK_NULL_HANDLE;
    NVSDK_NGX_Parameter* caps = nullptr;
    NVSDK_NGX_Parameter* params = nullptr;
    NVSDK_NGX_Handle* feature = nullptr;
    NVSDK_NGX_PerfQuality_Value quality{};
    unsigned w = 0, h = 0, out_w = 0, out_h = 0;
    bool rays = false;

    ~Session() {
        if (feature) NVSDK_NGX_VULKAN_ReleaseFeature(feature);
        if (params) NVSDK_NGX_VULKAN_DestroyParameters(params);
        if (caps) NVSDK_NGX_VULKAN_DestroyParameters(caps);
        if (device) NVSDK_NGX_VULKAN_Shutdown1(device);
    }
};

struct Image {
    VkImage image;
    VkImageView view;
    VkFormat format;
    unsigned width, height;
    unsigned padding;
};
struct Frame {
    Image color, output, depth, motion;
    Image diffuse, specular, normals, distance, diffuse_distance, disocclusion;
    float world_to_view[16], view_to_clip[16];
    float jitter_x, jitter_y, milliseconds;
    unsigned reset;
};
static_assert(sizeof(Image) == 32 && sizeof(Frame) == 464);
static_assert(offsetof(Image, format) == 16 && offsetof(Image, padding) == 28);
static_assert(offsetof(Frame, diffuse) == 128 && offsetof(Frame, disocclusion) == 288);
static_assert(offsetof(Frame, world_to_view) == 320 && offsetof(Frame, view_to_clip) == 384);
static_assert(offsetof(Frame, jitter_x) == 448 && offsetof(Frame, reset) == 460);
NVSDK_NGX_Resource_VK resource(const Image& i, bool write = false) {
    VkImageSubresourceRange all{VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1};
    return NVSDK_NGX_Create_ImageView_Resource_VK(i.view, i.image, all, i.format, i.width, i.height, write);
}
constexpr int flags = NVSDK_NGX_DLSS_Feature_Flags_IsHDR
    | NVSDK_NGX_DLSS_Feature_Flags_DepthInverted
    | NVSDK_NGX_DLSS_Feature_Flags_MVLowRes;
} // namespace

extern "C" {
Session* nre_ngx_open(const wchar_t* data, const wchar_t* binaries, unsigned rr, unsigned mode) {
    constexpr NVSDK_NGX_PerfQuality_Value modes[] = {
        NVSDK_NGX_PerfQuality_Value_DLAA, NVSDK_NGX_PerfQuality_Value_MaxQuality,
        NVSDK_NGX_PerfQuality_Value_Balanced, NVSDK_NGX_PerfQuality_Value_MaxPerf,
        NVSDK_NGX_PerfQuality_Value_UltraPerformance
    };
    if (mode >= sizeof(modes)/sizeof(modes[0])) return nullptr;
    Session* s = new(std::nothrow) Session();
    if (!s) return nullptr;
    s->quality = modes[mode];
    s->rays = rr != 0;
    s->binaries = binaries;
    s->common.PathListInfo = {&s->binaries, 1};
    s->info.SDKVersion = NVSDK_NGX_Version_API;
    s->info.FeatureID = s->rays ? NVSDK_NGX_Feature_RayReconstruction : NVSDK_NGX_Feature_SuperSampling;
    s->info.Identifier.IdentifierType = NVSDK_NGX_Application_Identifier_Type_Project_Id;
    s->info.Identifier.v.ProjectDesc = {project, NVSDK_NGX_ENGINE_TYPE_CUSTOM, version};
    s->info.ApplicationDataPath = data;
    s->info.FeatureInfo = &s->common;
    return s;
}
void nre_ngx_close(Session* s) { delete s; }

uint32_t nre_ngx_extensions(Session* s, VkInstance instance, VkPhysicalDevice gpu,
                            uint32_t* count, VkExtensionProperties** result) {
    if (!instance) return NVSDK_NGX_VULKAN_GetFeatureInstanceExtensionRequirements(&s->info, count, result);
    return NVSDK_NGX_VULKAN_GetFeatureDeviceExtensionRequirements(instance, gpu, &s->info, count, result);
}

uint32_t nre_ngx_init(Session* s, VkInstance instance, VkPhysicalDevice gpu, VkDevice device,
                      PFN_vkGetInstanceProcAddr instance_fn, PFN_vkGetDeviceProcAddr device_fn) {
    auto rc = NVSDK_NGX_VULKAN_Init_with_ProjectID(project, NVSDK_NGX_ENGINE_TYPE_CUSTOM, version,
        s->info.ApplicationDataPath, instance, gpu, device, instance_fn, device_fn, &s->common);
    if (NVSDK_NGX_FAILED(rc)) return rc;
    s->device = device;
    rc = NVSDK_NGX_VULKAN_GetCapabilityParameters(&s->caps);
    if (NVSDK_NGX_FAILED(rc)) return rc;
    int supported = 0;
    rc = s->caps->Get(s->rays ? NVSDK_NGX_Parameter_SuperSamplingDenoising_Available
                               : NVSDK_NGX_Parameter_SuperSampling_Available, &supported);
    if (NVSDK_NGX_FAILED(rc)) return rc;
    if (!supported) return NVSDK_NGX_Result_FAIL_FeatureNotSupported;
    return NVSDK_NGX_VULKAN_AllocateParameters(&s->params);
}

uint32_t nre_ngx_size(Session* s, unsigned w, unsigned h, unsigned* result) {
    unsigned max_w, max_h, min_w, min_h;
    float sharpness;
    s->out_w = w;
    s->out_h = h;
    auto query = s->rays ? NGX_DLSSD_GET_OPTIMAL_SETTINGS : NGX_DLSS_GET_OPTIMAL_SETTINGS;
    auto rc = query(s->caps, w, h, s->quality, &s->w, &s->h, &max_w, &max_h, &min_w, &min_h, &sharpness);
    if (NVSDK_NGX_FAILED(rc)) return rc;
    result[0] = s->w;
    result[1] = s->h;
    return rc;
}

uint32_t nre_ngx_create(Session* s, VkCommandBuffer cmd) {
    if (s->rays) {
        // E avoids the first-evaluation private clear hazards observed with
        // RR2 on Vulkan 621.47. Keep model policy local to this provider.
        constexpr auto preset = unsigned(NVSDK_NGX_RayReconstruction_Hint_Render_Preset_E);
        s->params->Set(NVSDK_NGX_Parameter_RayReconstruction_Hint_Render_Preset_DLAA, preset);
        s->params->Set(NVSDK_NGX_Parameter_RayReconstruction_Hint_Render_Preset_Quality, preset);
        s->params->Set(NVSDK_NGX_Parameter_RayReconstruction_Hint_Render_Preset_Balanced, preset);
        s->params->Set(NVSDK_NGX_Parameter_RayReconstruction_Hint_Render_Preset_Performance, preset);
        s->params->Set(NVSDK_NGX_Parameter_RayReconstruction_Hint_Render_Preset_UltraPerformance, preset);
        NVSDK_NGX_DLSSD_Create_Params p{};
        p.InWidth = s->w;
        p.InHeight = s->h;
        p.InTargetWidth = s->out_w;
        p.InTargetHeight = s->out_h;
        p.InPerfQualityValue = s->quality;
        p.InDenoiseMode = NVSDK_NGX_DLSS_Denoise_Mode_DLUnified;
        p.InRoughnessMode = NVSDK_NGX_DLSS_Roughness_Mode_Packed;
        p.InUseHWDepth = NVSDK_NGX_DLSS_Depth_Type_HW;
        p.InFeatureCreateFlags = flags;
        return NGX_VULKAN_CREATE_DLSSD_EXT1(s->device, cmd, 1, 1, &s->feature, s->params, &p);
    }
    NVSDK_NGX_DLSS_Create_Params p{};
    p.Feature.InWidth = s->w;
    p.Feature.InHeight = s->h;
    p.Feature.InTargetWidth = s->out_w;
    p.Feature.InTargetHeight = s->out_h;
    p.Feature.InPerfQualityValue = s->quality;
    p.InFeatureCreateFlags = flags | NVSDK_NGX_DLSS_Feature_Flags_AutoExposure;
    return NGX_VULKAN_CREATE_DLSS_EXT1(s->device, cmd, 1, 1, &s->feature, s->params, &p);
}

uint32_t nre_ngx_record(Session* s, VkCommandBuffer cmd, Frame* f) {
    auto color = resource(f->color);
    auto output = resource(f->output, true);
    auto depth = resource(f->depth);
    auto motion = resource(f->motion);
    // Motion already points to previous, in input pixels, with jitter removed.
    auto inputs = [&](auto& p) {
        p.pInDepth = &depth;
        p.pInMotionVectors = &motion;
        p.InRenderSubrectDimensions = {s->w, s->h};
        p.InJitterOffsetX = f->jitter_x;
        p.InJitterOffsetY = f->jitter_y;
        p.InMVScaleX = p.InMVScaleY = 1.f;
        p.InPreExposure = p.InExposureScale = 1.f;
        p.InReset = f->reset;
        p.InFrameTimeDeltaInMsec = f->milliseconds;
    };
    if (s->rays) {
        auto diffuse = resource(f->diffuse);
        auto specular = resource(f->specular);
        auto normals = resource(f->normals);
        auto distance = resource(f->distance);
        auto diffuse_distance = resource(f->diffuse_distance);
        auto disocclusion = resource(f->disocclusion);
        NVSDK_NGX_VK_DLSSD_Eval_Params p{};
        inputs(p);
        p.pInColor = &color;
        p.pInOutput = &output;
        p.pInDiffuseAlbedo = &diffuse;
        p.pInSpecularAlbedo = &specular;
        p.pInNormals = &normals;
        p.pInSpecularHitDistance = &distance;
        p.pInDiffuseHitDistance = &diffuse_distance;
        p.pInBiasCurrentColorMask = &disocclusion;
        p.pInWorldToViewMatrix = f->world_to_view;
        p.pInViewToClipMatrix = f->view_to_clip;
        return NGX_VULKAN_EVALUATE_DLSSD_EXT(cmd, s->feature, s->params, &p);
    }
    NVSDK_NGX_VK_DLSS_Eval_Params p{};
    inputs(p);
    p.Feature.pInColor = &color;
    p.Feature.pInOutput = &output;
    return NGX_VULKAN_EVALUATE_DLSS_EXT(cmd, s->feature, s->params, &p);
}
}
