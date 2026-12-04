#include <opencv2/imgproc.hpp>
#include <algorithm>
#include <cmath>
#include <vector>
#include <set>
#include <array>

namespace {
struct Oval {
    int rx, ry;
    std::vector<cv::Point> edge, outside;
};

std::vector<cv::Point> perimeter(int rx, int ry) {
    cv::Mat pixels = cv::Mat::zeros(2 * ry + 3, 2 * rx + 3, CV_8U);
    cv::Point center(rx + 1, ry + 1);
    cv::ellipse(pixels, center, {rx, ry}, 0, 0, 360, 255, 1);
    std::vector<cv::Point> points;
    cv::findNonZero(pixels, points);
    for (auto &p : points) p -= center;
    return points;
}

}

// Bound closed red strokes before attempting to read their contents. Local chroma
// subtraction compensates for coloured paper and shadows without erasing black print.
extern "C" int aa_question_enclosures(const unsigned char* rgb,int width,int height,bool red,
                                      int* output,int capacity) noexcept {
    try {
        cv::Mat image(height,width,CV_8UC3,const_cast<unsigned char*>(rgb));
        cv::Mat mask;
        if(red) {
            cv::Mat tint(height,width,CV_32F),chroma(height,width,CV_32F);
            for (int y=0;y<height;++y) for (int x=0;x<width;++x) {
                auto v=image.at<cv::Vec3b>(y,x);
                tint.at<float>(y,x)=v[0]-std::min(v[1],v[2]);
                chroma.at<float>(y,x)=v[0]-std::max(v[1],v[2]);
            }
            cv::Mat back1,back2;
            cv::blur(tint,back1,{49,49});
            cv::blur(chroma,back2,{49,49});
            cv::bitwise_and(tint-back1>9,chroma-back2>4,mask);
        } else {
            // Use the red channel so a red annotation does not become a dark circle.
            cv::Mat gray, paper;
            cv::extractChannel(image,gray,0);
            cv::GaussianBlur(gray,paper,{},4);
            mask=paper-gray>22;
        }
        std::set<std::array<int,4>> boxes;
        for(int gap: red?std::array<int,2>{3,5}:std::array<int,2>{1,3}) {
            cv::Mat joined;
            cv::morphologyEx(mask,joined,cv::MORPH_CLOSE,cv::getStructuringElement(cv::MORPH_ELLIPSE,{gap,gap}));
            std::vector<std::vector<cv::Point>> curves;
            std::vector<cv::Vec4i> hierarchy;
            cv::findContours(joined,curves,hierarchy,cv::RETR_CCOMP,cv::CHAIN_APPROX_SIMPLE);
            for(size_t i=0;i<curves.size();++i) {
                auto b=cv::boundingRect(curves[i]);
                const auto density=cv::contourArea(curves[i])/b.area();
                if(std::min(b.width,b.height)<7 || std::max(b.width,b.height)>.12*std::max(width,height)
                   || b.width<=.45*b.height || b.width>=(red?4.2:1.9)*b.height) continue;
                if(hierarchy[i][3]<0) {
                    // An open pen line has no hole. Use it only if it follows an ellipse
                    // on most of its perimeter; a check, underline or numeral cannot qualify.
                    if(!red || hierarchy[i][2]>=0 || curves[i].size()<8 || density>.4) continue;
                    const auto ellipse=cv::fitEllipse(curves[i]);
                    const double rx=ellipse.size.width*.5, ry=ellipse.size.height*.5;
                    if(rx<3 || ry<3 || rx+ry>2.*std::max(b.width,b.height)) continue;
                    const double tilt=ellipse.angle*CV_PI/180, co=std::cos(tilt), si=std::sin(tilt);
                    int sectors=0;
                    for(int a=0;a<36;++a) {
                        double t=2*CV_PI*a/36, u=rx*std::cos(t), v=ry*std::sin(t);
                        cv::Point point(cvRound(ellipse.center.x+co*u-si*v),cvRound(ellipse.center.y+si*u+co*v));
                        int tolerance=std::max(1,cvRound(.12*std::min(rx,ry)));
                        cv::Rect region(point.x-tolerance,point.y-tolerance,2*tolerance+1,2*tolerance+1);
                        region &= cv::Rect(0,0,width,height);
                        if(!region.empty() && cv::countNonZero(mask(region))) ++sectors;
                    }
                    if(sectors<30) continue;
                } else {
                    auto bounds=cv::minAreaRect(curves[i]);
                    if(density<.46 || (!red && density>.86)
                       || cv::contourArea(curves[i])>.90*bounds.size.area()) continue;
                }
                boxes.insert({b.x,b.y,b.width,b.height});
            }
        }
        int n=0;
        for(const auto& b:boxes) {
            if(n<capacity) std::copy(b.begin(),b.end(),output+4*n);
            ++n;
        }
        return n;
    }catch(...){return -1;}
}

namespace {
std::vector<Oval> templates() {
    std::vector<Oval> result;
    for (int rx : {14,17,19,21,24,25,33,45,58})
        for (int ry : {13,16,20,24,28})
            if (rx >= .54 * ry && rx <= 3.6 * ry)
                result.push_back({rx,ry,perimeter(rx,ry),perimeter(rx+5,ry+5)});
    return result;
}

float coverage(const cv::Mat& mask, int x, int y, const std::vector<cv::Point>& offsets) {
    int hit = 0;
    for (const auto& p : offsets) hit += mask.ptr<unsigned char>(y+p.y)[x+p.x] != 0;
    return static_cast<float>(hit) / offsets.size();
}
}

// Compare the ink on a possible perimeter with the paper immediately outside it.
// Coordinates and extent come from an OCR numeral; dimensions are in printed-glyph units.
extern "C" int aa_question_oval(const unsigned char* rgb, int width, int height,
        double x, double y, double glyph, double uncertainty, double line_height, bool red) noexcept {
    try {
        const double scale = 16.0 / glyph;
        const int left = std::max(0, static_cast<int>(x-6*glyph-uncertainty));
        const int top = std::max(0, static_cast<int>(y-4*glyph));
        const int right = std::min(width, static_cast<int>(x+6*glyph+uncertainty));
        const int bottom = std::min(height, static_cast<int>(y+4*glyph));
        if (right <= left || bottom <= top) return 0;
        cv::Mat page(height,width,CV_8UC3,const_cast<unsigned char*>(rgb));
        cv::Mat tile,paper;
        cv::resize(page(cv::Rect(left,top,right-left,bottom-top)),tile,{},scale,scale);
        cv::GaussianBlur(tile,paper,{},5.6);
        cv::Mat ink(tile.size(),CV_8U);
        for (int j=0;j<tile.rows;++j) for (int i=0;i<tile.cols;++i) {
            auto a=tile.at<cv::Vec3b>(j,i), b=paper.at<cv::Vec3b>(j,i);
            int dr=b[0]-a[0], dg=b[1]-a[1], db=b[2]-a[2];
            double contrast=(dr+dg+db)/3.0;
            int chroma=std::min(dg,db)-dr;
            ink.at<unsigned char>(j,i)=(red ? chroma>1 && contrast>3
                : contrast>12 && chroma<std::max(5.,contrast*.25)) ? 0 : 255;
        }
        cv::Mat distance,near;
        cv::distanceTransform(ink,distance,cv::DIST_L2,3);
        cv::compare(distance,2.1,near,cv::CMP_LT);
        const double cx=(x-left)*scale, cy=(y-top)*scale;
        const double dx=uncertainty>0 ? 12+uncertainty*scale : 11;
        const double dy=std::min(15.,line_height*scale*.5);
        static const auto shapes=templates();
        for (const auto& s:shapes) {
            if (!red && (s.rx > 25 || s.rx > 1.8*s.ry)) continue;
            // Leading labels begin at the OCR row's left edge. A loop farther left
            // encloses a margin correction or an answer letter.
            const double xmin=uncertainty>0 ? cx-dx : cx-4;
            int x0=std::max(s.rx+5,static_cast<int>(std::ceil(xmin)));
            int x1=std::min(near.cols-s.rx-6,static_cast<int>(cx+dx));
            int y0=std::max(s.ry+5,static_cast<int>(std::ceil(cy-dy)));
            int y1=std::min(near.rows-s.ry-6,static_cast<int>(cy+dy));
            for (int j=y0;j<=y1;++j) for (int i=x0;i<=x1;++i) {
                float support=coverage(near,i,j,s.edge);
                if (support<.86f) continue;
                if (support-.28f*coverage(near,i,j,s.outside)>.815f) return 1;
            }
        }
        return 0;
    } catch (...) { return -1; }
}
