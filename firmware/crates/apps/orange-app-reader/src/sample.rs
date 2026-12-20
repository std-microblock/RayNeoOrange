//! Built-in offline Chinese reading passage for the 《阅读》 app.
//!
//! Ships out-of-the-box so the wearer can experience both `PitchFollow` and
//! `AutoRollSpeed` immediately without an active BLE connection; seamlessly replaced
//! as soon as `ReaderMessage::Meta` or `ReaderMessage::Chunk` arrives from Companion.

/// Default book title shown in the minimal top header before BLE books arrive.
pub const DEFAULT_TITLE: &str = "《三体》";

/// Default chapter subtitle shown in the minimal top header before BLE books arrive.
pub const DEFAULT_CHAPTER: &str = "第三章";

/// Poetic built-in Chinese sci-fi passage (~28 wrapped lines at `380px`, `16px` CJK font).
pub const SAMPLE_PASSAGE: &str = concat!(
    "　　夜色漫过观测台的穹顶，群星在澄澈的微光里缓缓沉降。远处射电天线的轮廓静默如碑，将来自深空的微弱脉冲折入静谧的走廊。\n",
    "　　他站在窗前，目光穿过薄雾与松林，仿佛能听见时间在光年之外低声回响。人类总习惯以昼夜丈量尺步，却鲜少俯身倾听宇宙以亿万年为单位的呼吸。\n",
    "　　屏幕上的波形曲线再次轻颤，像秋夜湖面掠过的一缕微风。那些看似杂乱无章的噪点深处，隐藏着极度克制而精密的节律，如同遥远文明在黑暗边沿点燃的一盏孤灯。\n",
    "　　“我们仰望星空时，星空也在以同样的耐心审视着我们。”笔记本的扉页上留着这样一行褪色的钢笔字。墨迹早已干涸，纸页却仿佛仍带着十余年前那场寒夜的余温。\n",
    "　　风沿着山脊掠过，松涛阵阵，如潮水拍打着无形堤岸。观测室里只有仪器冷却风扇柔和的低鸣，仪表盘上一抹幽绿的微光映在玻璃上，与天际最亮的那颗星悄然重合。\n",
    "　　如果群星之间真有航道，那它既不在海图里，也不在星表上，而藏在每一次对未知毫不退缩的凝望之中。微弱的光束跨越漫长虚空，只为抵达一双愿意读懂它的眼睛。\n",
    "　　黎明尚未到来，东方的山影却已透出几分淡淡的灰蓝。他合上记录册，轻轻呼出一口气。漫长的守望才刚刚开始，而宇宙的回音，已经落在了这一页安静的字里行间。\n",
    "　　给岁月以文明，而不是给文明以岁月。当第一缕晨风拂过观测台栏杆时，所有的疑问都化作沉静的期待，在微光与静默之间缓缓铺展。"
);
